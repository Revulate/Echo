//! Color palette for Echo GPUI
//!
//! Colors are GPUI `Hsla` values resolved from the current theme settings.

use crate::backend::settings::{self, HighlightColorKind};
use gpui::{Hsla, Rgba};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Global version counter - incremented when theme changes
static THEME_VERSION: AtomicU64 = AtomicU64::new(0);

/// Identity of the resolved theme: this module's invalidation counter plus the
/// settings-side theme version. Both are atomics, so a cache hit never touches
/// the settings mutex, and a change made anywhere (OS theme flip, palette edit,
/// settings import) is visible before the polling coordinator drains its event.
type ThemeCacheKey = (u64, u64);

#[inline]
fn theme_cache_key() -> ThemeCacheKey {
    (
        THEME_VERSION.load(Ordering::Acquire),
        settings::get_theme_settings_version(),
    )
}

thread_local! {
    /// Thread-local cache: (cache key, theme_mode)
    static THEME_CACHE: Cell<Option<(ThemeCacheKey, ThemeMode)>> = const { Cell::new(None) };
    /// Thread-local primary-text override parsed once per theme version.
    static PRIMARY_TEXT_OVERRIDE_CACHE: Cell<Option<(ThemeCacheKey, Option<Hsla>)>> =
        const { Cell::new(None) };
    /// Thread-local custom/theme-file palette snapshot, so custom themes do not
    /// clone the whole palette out of settings for every color lookup.
    static PALETTE_CACHE: RefCell<Option<(ThemeCacheKey, Rc<CachedPalette>)>> =
        const { RefCell::new(None) };
    static SWITCH_STYLE_CACHE: Cell<Option<(ThemeCacheKey, settings::SwitchOnStyle)>> =
        const { Cell::new(None) };
}

pub fn settings_switch_uses_accent() -> bool {
    let key = theme_cache_key();
    let style = SWITCH_STYLE_CACHE.with(|cache| {
        if let Some((cached_key, style)) = cache.get()
            && cached_key == key
        {
            return style;
        }
        let style = settings::get_switch_on_style();
        cache.set(Some((key, style)));
        style
    });
    style == settings::SwitchOnStyle::Accent
}

/// Identity of every input the palette resolves from, for retained UI that
/// holds painted colors and must rebuild when any of them changes.
pub fn render_key() -> (u64, u64, bool) {
    let (version, settings_version) = theme_cache_key();
    (
        version,
        settings_version,
        settings::get_window_transparent_cached(),
    )
}

/// Call this when theme settings change to invalidate the cache
pub fn invalidate_theme_cache() {
    THEME_VERSION.fetch_add(1, Ordering::Release);
}

/// Get cached theme mode, recomputing only when the cache key changes
fn cached_theme() -> ThemeMode {
    let key = theme_cache_key();
    THEME_CACHE.with(|cache| {
        if let Some((cached_key, mode)) = cache.get()
            && cached_key == key
        {
            return mode;
        }

        let mode = compute_theme_mode();
        cache.set(Some((key, mode)));
        mode
    })
}

/// Convert a hex color (#AARRGGBB, #RRGGBB, or #RGB) to GPUI's Hsla.
///
/// Any alpha channel in an `#AARRGGBB` value is ignored here (result is opaque);
/// use [`hex_to_hsla_argb`] when the stored alpha should be honored.
pub fn hex_to_hsla(hex: &str) -> Option<Hsla> {
    let (r, g, b) = settings::hex_to_rgb(hex)?;
    Some(rgb_to_hsla(r, g, b, 1.0))
}

/// Convert an `#AARRGGBB`/`#RRGGBB`/`#RGB` color to Hsla, honoring the alpha
/// channel when present and falling back to `default_alpha` otherwise.
///
/// Each highlight type has a default alpha (e.g. self-mention 127/255) that
/// applies unless the user has stored an explicit 8-digit color.
pub fn hex_to_hsla_argb(hex: &str, default_alpha: f32) -> Option<Hsla> {
    let (r, g, b, a) = settings::hex_to_rgba(hex)?;
    let alpha = a.map(|a| a as f32 / 255.0).unwrap_or(default_alpha);
    Some(rgb_to_hsla(r, g, b, alpha))
}

/// Convert 8-bit RGB channels plus a normalized alpha into GPUI Hsla.
fn rgb_to_hsla(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    let (h, s, l) = crate::backend::settings::rgb_to_hsl(r, g, b);
    Hsla { h, s, l, a }
}

/// Per-highlight-type default background alphas (rgba alpha / 255).
///
/// Used when the stored highlight color has no explicit alpha channel.
pub mod highlight_alpha {
    /// Self-mention / phrase-fallback / whisper: rgba(_, _, _, 127).
    pub const MENTION: f32 = 127.0 / 255.0;
    pub const WHISPER: f32 = 127.0 / 255.0;
    pub const PHRASE: f32 = 127.0 / 255.0;
    /// Self-message: rgba(0,118,221,115).
    pub const SELF_MESSAGE: f32 = 115.0 / 255.0;
    /// Redeemed: rgba(28,126,141,60).
    pub const REDEEMED: f32 = 60.0 / 255.0;
    /// First message: rgba(72,127,63,60).
    pub const FIRST_MESSAGE: f32 = 60.0 / 255.0;
    /// Elevated / HypeChat: rgba(255,174,66,60).
    pub const ELEVATED: f32 = 60.0 / 255.0;
    /// Reply thread: rgba(143,48,24,60).
    pub const REPLY_THREAD: f32 = 60.0 / 255.0;
    /// Subscription: rgba(196,102,255,100).
    pub const SUBSCRIPTION: f32 = 100.0 / 255.0;
    /// Watch streak: rgba(0,130,255,70).
    pub const WATCH_STREAK: f32 = 70.0 / 255.0;
    /// Announcement: rgba(255,102,237,100).
    pub const ANNOUNCEMENT: f32 = 100.0 / 255.0;
    /// Custom user/badge rules and the generic highlighted-message tint.
    pub const HIGHLIGHTED: f32 = 100.0 / 255.0;
    /// AutoMod-held row wash: grey applied strongly enough to read as "held"
    /// while keeping the caught text legible.
    pub const AUTOMOD: f32 = 115.0 / 255.0;
}

/// Lighten an Hsla color by increasing lightness
fn lighten_hsla(color: Hsla, amount: f32) -> Hsla {
    Hsla {
        h: color.h,
        s: color.s,
        l: (color.l + amount).min(1.0),
        a: color.a,
    }
}

/// Current theme mode
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemeMode {
    Dark,
    Light,
    Midnight,
    Custom,
    ThemeFile,
}

/// Get current theme mode (cached - fast path for render loops)
pub fn current_theme() -> ThemeMode {
    cached_theme()
}

fn compute_theme_mode() -> ThemeMode {
    match settings::get_theme().as_deref() {
        Some(t) if t.eq_ignore_ascii_case("light") => ThemeMode::Light,
        Some(t) if t.eq_ignore_ascii_case("system") => system_theme_mode(),
        Some(t) if t.eq_ignore_ascii_case("midnight") => ThemeMode::Midnight,
        Some(t) if t.eq_ignore_ascii_case("custom") => ThemeMode::Custom,
        Some(t) if t.eq_ignore_ascii_case("theme file") => ThemeMode::ThemeFile,
        _ => ThemeMode::Dark,
    }
}

fn system_theme_mode() -> ThemeMode {
    if settings::get_resolved_system_theme_prefers_light().unwrap_or(false) {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    }
}

/// True when chat is painted on a light background.
///
/// Derived from the resolved surface color rather than the [`ThemeMode`]
/// discriminant, so a custom palette or theme file that happens to be light
/// classifies correctly instead of falling into the dark branch.
pub fn is_light_surface() -> bool {
    bg_surface().l > 0.5
}

/// Pull a Twitch-supplied user color into a readable range for the active
/// theme.
///
/// Twitch user colors are mostly chosen for dark backgrounds, so on a light
/// theme the pale entries render as near-invisible text (and the
/// similar-message dim makes them worse); on a dark theme the very dark
/// entries, such as navy, do the same. The color is measured against the chat
/// background ([`bg_void`], which the message list paints) and only its
/// lightness changes; see `readable_user_color`.
pub fn normalize_user_color(color: Hsla) -> Hsla {
    readable_user_color(color, user_color_reference(bg_void()))
}

/// A sample username in readable form on a chat row filled with `row`, such as
/// a highlight color, over the chat background.
pub fn username_on_row(color: Hsla, row: Hsla) -> Hsla {
    readable_user_color(color, opaque_composite(bg_void(), row))
}

/// The surface a username's contrast is measured against.
///
/// Where names are darkened (black reads better on the background, and still
/// does under the wash) that is the background under the light hover wash,
/// the darkest fill a row routinely shows (the zebra overlay is lighter).
/// A darker name only gains contrast on the lighter bare background, so one
/// target covers both. Measured against the bare background, pale names (tan,
/// cyan, periwinkle) landed on the 4.5:1 boundary, dipped below it after 8-bit
/// rounding, and fell to about 4:1 on hovered or zebra rows.
///
/// Where names are lightened the reference stays the bare background: a
/// darker reference would stop a lightened name short of 4.5:1 on it. The
/// direction is decided by luminance, as [`readable_user_color`] decides it,
/// not by HSL lightness, which calls a saturated blue such as #4040FF light.
fn user_color_reference(chat_background: Hsla) -> Hsla {
    let washed = opaque_composite(chat_background, hsla(0.0, 0.0, 0.0, LIGHT_HOVER_WASH));
    if text_on_aa(chat_background).l == 0.0 && text_on_aa(washed).l == 0.0 {
        washed
    } else {
        chat_background
    }
}

/// A username color on `surface`: its [`nearest_lightness`] at
/// [`CONTRAST_TEXT_MIN`].
///
/// A username is drawn at the chat body size, below WCAG's large-text
/// threshold, and is the only label on the speaker, so it gets the AA
/// normal-text floor rather than the 3:1 large-text one.
fn readable_user_color(color: Hsla, surface: Hsla) -> Hsla {
    nearest_lightness(color, surface, CONTRAST_TEXT_MIN)
}

/// Adjust `color`'s HSL lightness until its WCAG contrast against `surface`
/// reaches `minimum`, or to black or white when nothing at its hue does.
///
/// - Colors that already meet the target are returned unchanged.
/// - Hue, saturation and alpha are always kept, so a name keeps its identity.
/// - Lightness moves toward black when black reads better on `surface` than
///   white does, and toward white otherwise.
/// - A target up to [`CONTRAST_TEXT_MIN`] is always reachable: one of black and
///   white has at least sqrt(21) ~ 4.58:1 against any surface. At fixed hue and saturation
///   luminance rises monotonically with HSL lightness, so the span between the
///   original lightness and that extreme has a single pass/fail boundary, and a
///   binary search returns the readable lightness closest to the original in
///   that direction, which is not necessarily the closest one overall.
/// - Alpha on either color is ignored, like [`contrast_ratio`]; a translucent
///   window background is measured as its opaque theme color.
fn nearest_lightness(color: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    if contrast_ratio(color, surface) >= minimum {
        return color;
    }
    let mut readable = text_on_aa(surface).l;
    let mut unreadable = color.l;
    // 16 halvings resolve lightness to 1/65536, far below one 8-bit step.
    for _ in 0..16 {
        let l = (readable + unreadable) * 0.5;
        if contrast_ratio(Hsla { l, ..color }, surface) >= minimum {
            readable = l;
        } else {
            unreadable = l;
        }
    }
    Hsla {
        l: readable,
        ..color
    }
}

/// The resolved custom or theme-file palette, with the subtle rule a custom
/// theme derives from it.
struct CachedPalette {
    entries: settings::GeneratedPalette,
    border_subtle: Hsla,
}

/// The subtle rule for a generated palette: its hover fill moved just far
/// enough to show on that fill, so it also shows on every surface behind it.
fn generated_border_subtle(hover: Hsla) -> Hsla {
    nearest_lightness(hover, hover, CONTRAST_SUBTLE_RULE_MIN)
}

/// Raise a generated palette's muted text and border to the floors the
/// built-in themes keep on `bg_hover`, the surface closest to them, and keep
/// secondary text a step stronger than muted text. The small margins cover
/// rounding to 8-bit hex.
pub fn qualify_generated_palette(
    mut palette: settings::GeneratedPalette,
) -> settings::GeneratedPalette {
    const SECONDARY_OVER_MUTED: f32 = 1.2;
    let Some(hover) = hex_to_hsla(&palette.bg_hover) else {
        return palette;
    };
    // Returns the contrast the entry ends up with.
    let raise = |entry: &mut String, minimum: f32| {
        let color = nearest_lightness(hex_to_hsla(entry)?, hover, minimum);
        *entry = settings::hsl_to_hex(color.h, color.s, color.l);
        Some(contrast_ratio(color, hover))
    };
    if let Some(muted) = raise(&mut palette.text_muted, CONTRAST_TEXT_MIN + 0.05) {
        raise(&mut palette.text_secondary, muted * SECONDARY_OVER_MUTED);
    }
    raise(&mut palette.border, CONTRAST_RULE_MIN + 0.05);
    palette
}

/// Get the generated palette for the resolved custom theme, cached per theme
/// cache key so a palette is generated (and cloned out of settings) at most
/// once per theme change instead of once per color lookup.
fn cached_palette() -> Rc<CachedPalette> {
    let key = theme_cache_key();
    PALETTE_CACHE.with(|cache| {
        {
            let cached = cache.borrow();
            if let Some((cached_key, palette)) = &*cached
                && *cached_key == key
            {
                return Rc::clone(palette);
            }
        }

        let entries = if current_theme() == ThemeMode::ThemeFile {
            settings::get_custom_theme_file_palette().unwrap_or_else(settings::get_custom_palette)
        } else {
            settings::get_custom_palette()
        };
        let palette = Rc::new(CachedPalette {
            border_subtle: generated_border_subtle(
                hex_to_hsla(&entries.bg_hover).unwrap_or(DARK_HOVER),
            ),
            entries,
        });
        *cache.borrow_mut() = Some((key, Rc::clone(&palette)));
        palette
    })
}

/// The generated custom-theme palette entries a color can follow.
#[derive(Clone, Copy)]
enum PaletteSlot {
    BgVoid,
    BgSurface,
    BgPlate,
    BgElevated,
    BgHover,
    TextPrimary,
    TextSecondary,
    TextMuted,
    Border,
}

impl PaletteSlot {
    fn hex(self, palette: &settings::GeneratedPalette) -> &str {
        match self {
            Self::BgVoid => &palette.bg_void,
            Self::BgSurface => &palette.bg_surface,
            Self::BgPlate => &palette.bg_plate,
            Self::BgElevated => &palette.bg_elevated,
            Self::BgHover => &palette.bg_hover,
            Self::TextPrimary => &palette.text_primary,
            Self::TextSecondary => &palette.text_secondary,
            Self::TextMuted => &palette.text_muted,
            Self::Border => &palette.border,
        }
    }
}

/// Get a color from the generated custom theme palette
fn custom_color(slot: PaletteSlot, fallback: Hsla) -> Hsla {
    hex_to_hsla(slot.hex(&cached_palette().entries)).unwrap_or(fallback)
}

/// Dispatch color based on current theme.
/// Reduces boilerplate in individual color functions.
/// For colors that support custom theme, pass the palette slot they follow.
#[inline]
fn theme_color(dark: Hsla, light: Hsla, midnight: Hsla, custom_field: Option<PaletteSlot>) -> Hsla {
    match current_theme() {
        ThemeMode::Dark => dark,
        ThemeMode::Light => light,
        ThemeMode::Midnight => midnight,
        ThemeMode::Custom | ThemeMode::ThemeFile => match custom_field {
            Some(field) => custom_color(field, dark),
            None => dark,
        },
    }
}

thread_local! {
    /// The native window whose element tree is currently being built.
    ///
    /// GPUI builds and paints one window at a time on the UI thread. Keeping
    /// this role alive for the full frame lets retained chat-paint callbacks
    /// share the main window's background policy without leaking translucent
    /// theme fills into explicitly opaque native popouts.
    static MAIN_WINDOW_FRAME: Cell<bool> = const { Cell::new(false) };
}

/// Enter the main native window's render frame.
pub(crate) fn begin_main_window_frame() {
    MAIN_WINDOW_FRAME.with(|active| active.set(true));
}

/// Enter a secondary native window's render frame.
pub(crate) fn begin_secondary_window_frame() {
    MAIN_WINDOW_FRAME.with(|active| active.set(false));
}

/// Whether GPUI is currently building or painting the main native window.
///
/// The marker deliberately spans the full window frame so low-level retained
/// paint callbacks can keep process-global diagnostics scoped to the window
/// that owns Echo's metrics overlay.
pub(crate) fn main_window_frame_active() -> bool {
    MAIN_WINDOW_FRAME.with(Cell::get)
}

fn apply_window_background_transparency(color: Hsla, transparent_alpha: f32) -> Hsla {
    let main_window_frame = main_window_frame_active();
    if main_window_frame && settings::get_window_transparent_cached() {
        color.opacity(transparent_alpha)
    } else {
        color
    }
}

/// Variant for colors where Dark and Midnight share the same value
#[inline]
fn theme_color_dark_midnight(
    dark_midnight: Hsla,
    light: Hsla,
    custom_field: Option<PaletteSlot>,
) -> Hsla {
    theme_color(dark_midnight, light, dark_midnight, custom_field)
}

/// One built-in theme's background stack, darkest first in the dark themes.
struct SurfaceStack {
    void: Hsla,
    plate: Hsla,
    surface: Hsla,
    elevated: Hsla,
}

/// Dark ("Balanced") sits a visible lightness step above Midnight ("True
/// black") on every layer; at Midnight's depth the two read as one theme.
const DARK_SURFACES: SurfaceStack = SurfaceStack {
    void: hsla(0.0, 0.0, 0.06, 1.0),
    plate: hsla(0.0, 0.0, 0.08, 1.0),
    surface: hsla(0.0, 0.0, 0.10, 1.0),
    elevated: hsla(0.0, 0.0, 0.14, 1.0),
};

const MIDNIGHT_SURFACES: SurfaceStack = SurfaceStack {
    void: hsla(240.0 / 360.0, 0.15, 0.01, 1.0),
    plate: hsla(240.0 / 360.0, 0.10, 0.03, 1.0),
    surface: hsla(240.0 / 360.0, 0.12, 0.05, 1.0),
    elevated: hsla(240.0 / 360.0, 0.12, 0.08, 1.0),
};

const LIGHT_SURFACES: SurfaceStack = SurfaceStack {
    void: hsla(0.0, 0.0, 0.96, 1.0),
    plate: hsla(0.0, 0.0, 0.98, 1.0),
    surface: hsla(0.0, 0.0, 1.0, 1.0),
    elevated: hsla(0.0, 0.0, 1.0, 1.0),
};

const DARK_TEXT_PRIMARY: Hsla = hsla(0.0, 0.0, 1.0, 1.0);
const LIGHT_TEXT_PRIMARY: Hsla = hsla(0.0, 0.0, 0.08, 1.0);

/// Opaque preview colors of one theme, for the Appearance theme cards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePreviewSurfaces {
    /// Chat background (`bg_void`).
    pub background: Hsla,
    /// Sidebar and header chrome (`bg_plate`).
    pub sidebar: Hsla,
    /// Standard border (`border`).
    pub border: Hsla,
    /// Primary text before any user override.
    pub text: Hsla,
}

/// Preview colors for a built-in theme, whichever theme is active.
///
/// Reads the same constants the live theme resolves from, so a card cannot
/// drift from its theme. Window transparency is ignored. Custom and theme-file
/// modes have no fixed preview and get Dark's.
pub fn theme_preview_surfaces(mode: ThemeMode) -> ThemePreviewSurfaces {
    match mode {
        ThemeMode::Dark | ThemeMode::Custom | ThemeMode::ThemeFile => ThemePreviewSurfaces {
            background: DARK_SURFACES.void,
            sidebar: DARK_SURFACES.plate,
            border: DARK_BORDER,
            text: DARK_TEXT_PRIMARY,
        },
        ThemeMode::Midnight => ThemePreviewSurfaces {
            background: MIDNIGHT_SURFACES.void,
            sidebar: MIDNIGHT_SURFACES.plate,
            border: MIDNIGHT_BORDER,
            text: DARK_TEXT_PRIMARY,
        },
        ThemeMode::Light => ThemePreviewSurfaces {
            background: LIGHT_SURFACES.void,
            sidebar: LIGHT_SURFACES.plate,
            border: LIGHT_BORDER,
            text: LIGHT_TEXT_PRIMARY,
        },
    }
}

/// Void background (darkest) - behind everything
pub fn bg_void() -> Hsla {
    apply_window_background_transparency(
        theme_color(
            DARK_SURFACES.void,
            LIGHT_SURFACES.void,
            MIDNIGHT_SURFACES.void,
            Some(PaletteSlot::BgVoid),
        ),
        0.28,
    )
}

/// Surface background - main content areas
pub fn bg_surface() -> Hsla {
    apply_window_background_transparency(
        theme_color(
            DARK_SURFACES.surface,
            LIGHT_SURFACES.surface,
            MIDNIGHT_SURFACES.surface,
            Some(PaletteSlot::BgSurface),
        ),
        0.84,
    )
}

/// Neutral gray focus surface for the active split header.
///
/// Dark surfaces are lifted; already-light surfaces are shaded by the same
/// amount because pure white cannot be lightened. The hue is dropped so tinted
/// custom palettes get a plain gray step, like the zebra row overlay; this
/// lands near #262626 on Dark and #1a1a1a on Midnight.
/// Window transparency is kept from the resolved surface.
pub fn active_split_header_bg() -> Hsla {
    let surface = bg_surface();
    let lightness = if surface.l >= 0.5 {
        (surface.l - 0.05).max(0.0)
    } else {
        (surface.l + 0.05).min(1.0)
    };
    hsla(0.0, 0.0, lightness, surface.a)
}

/// Quiet Settings-only group fill.
///
/// Light settings popouts otherwise place white groups on a white page. A
/// small cool-gray wash gives groups an edge without changing chat, overlay,
/// or ordinary application surfaces. Dark themes deliberately retain their
/// existing surface color.
pub fn settings_group_surface() -> Hsla {
    let surface = bg_surface();
    if is_light_surface() {
        opaque_composite(surface, hsla(218.0 / 360.0, 0.25, 0.65, 0.06))
    } else {
        surface
    }
}

/// Hairline color for [`settings_group_surface`].
///
/// Uses a contrast-qualified subtle border on both light and dark/Midnight
/// themes so grouped cards have crisp, quiet separation without heavy chrome.
pub fn settings_group_border(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::GroupBorder,
        surface,
        border_subtle(),
        CONTRAST_SUBTLE_RULE_MIN,
        qualify_by_lightness,
    )
}

fn settings_switch_off_track(light: bool, enabled: bool) -> Hsla {
    match (light, enabled) {
        // Both light values clear 3:1 against the quiet light group fill while
        // remaining visibly secondary to the on state.
        (true, true) => Hsla::from(Rgba {
            r: 102.0 / 255.0,
            g: 112.0 / 255.0,
            b: 133.0 / 255.0,
            a: 1.0,
        }),
        (true, false) => Hsla::from(Rgba {
            r: 123.0 / 255.0,
            g: 132.0 / 255.0,
            b: 148.0 / 255.0,
            a: 1.0,
        }),
        // Dark keeps its low-key appearance. The disabled value is dimmer
        // than the enabled-off track while still clearing the non-text
        // threshold against Dark's group surface, the lightest dark one.
        (false, true) => Hsla::from(Rgba {
            r: 107.0 / 255.0,
            g: 114.0 / 255.0,
            b: 128.0 / 255.0,
            a: 1.0,
        }),
        (false, false) => Hsla::from(Rgba {
            r: 98.0 / 255.0,
            g: 105.0 / 255.0,
            b: 120.0 / 255.0,
            a: 1.0,
        }),
    }
}

fn settings_switch_on_track(light: bool, enabled: bool) -> Hsla {
    // Keep state quiet and neutral. Accent marks selection, keyboard focus,
    // and primary actions; it is not the settings on-state.
    let lightness = match (light, enabled) {
        (true, true) => 0.22,
        (true, false) => 0.32,
        (false, true) => 0.88,
        (false, false) => 0.68,
    };
    hsla(0.0, 0.0, lightness, 1.0)
}

/// Settings switch fill with contrast-qualified neutral state tokens.
///
/// Callers keep disabled controls opaque; dimming a complete switch with an
/// element opacity would undo this token's 3:1 guarantee.
pub fn settings_switch_track(is_on: bool, enabled: bool) -> Hsla {
    let style = if settings_switch_uses_accent() {
        settings::SwitchOnStyle::Accent
    } else {
        settings::SwitchOnStyle::Neutral
    };
    resolve_switch_track(
        style,
        is_on,
        enabled,
        settings_group_surface(),
        if is_on && style == settings::SwitchOnStyle::Accent {
            switch_accent()
        } else {
            DEFAULT_ACCENT
        },
    )
}

fn resolve_switch_track(
    style: settings::SwitchOnStyle,
    is_on: bool,
    enabled: bool,
    surface: Hsla,
    accent: Hsla,
) -> Hsla {
    if is_on && style == settings::SwitchOnStyle::Accent {
        contrast_token(
            if enabled {
                ContrastRole::SwitchAccentOnTrack
            } else {
                ContrastRole::SwitchAccentDisabledOnTrack
            },
            surface,
            accent,
            CONTRAST_NON_TEXT_MIN,
            if enabled {
                qualify_accent_switch_track
            } else {
                qualify_disabled_accent_switch_track
            },
        )
    } else if is_on {
        contrast_token(
            if enabled {
                ContrastRole::SwitchOnTrack
            } else {
                ContrastRole::SwitchDisabledOnTrack
            },
            surface,
            settings_switch_on_track(surface.l > 0.5, enabled),
            CONTRAST_NON_TEXT_MIN,
            qualify_switch_track,
        )
    } else {
        contrast_token(
            if enabled {
                ContrastRole::SwitchOffTrack
            } else {
                ContrastRole::SwitchDisabledTrack
            },
            surface,
            settings_switch_off_track(surface.l > 0.5, enabled),
            CONTRAST_NON_TEXT_MIN,
            qualify_switch_track,
        )
    }
}

/// Switches honor stored ARGB alpha without changing other accent consumers.
fn switch_accent() -> Hsla {
    settings_colors().switch_accent
}

/// One highlight color as stored, parsed but not yet given a default alpha.
type StoredRgba = Option<(u8, u8, u8, Option<u8>)>;

/// Accent and highlight colors parsed from settings once per
/// [`SettingsColorsKey`].
///
/// The row paint path resolves highlight tints and borders per visible
/// highlighted row; reading them straight from settings took the settings
/// mutex and cloned a string each time. `AccentChanged` bumps the theme
/// version and `HighlightColorChanged` the separate highlight version, so the
/// next read after an edit sees the new value.
#[derive(Clone, Copy)]
struct SettingsColors {
    accent: Hsla,
    switch_accent: Hsla,
    highlights: [StoredRgba; HighlightColorKind::COUNT],
}

thread_local! {
    static SETTINGS_COLORS_CACHE: Cell<Option<(SettingsColorsKey, SettingsColors)>> =
        const { Cell::new(None) };
}

/// The theme cache key plus the highlight color version.
type SettingsColorsKey = (ThemeCacheKey, u64);

/// Version of the user's highlight colors, for retained UI that holds a
/// painted highlight color (a tab's mention tint, an activity row's source
/// bar). Theme and accent changes are covered by [`render_key`] instead.
pub fn highlight_render_key() -> u64 {
    settings::get_highlight_colors_version()
}

fn settings_colors() -> SettingsColors {
    let key = (theme_cache_key(), highlight_render_key());
    SETTINGS_COLORS_CACHE.with(|cache| {
        if let Some((cached_key, colors)) = cache.get()
            && cached_key == key
        {
            return colors;
        }
        let colors = load_settings_colors();
        cache.set(Some((key, colors)));
        colors
    })
}

fn load_settings_colors() -> SettingsColors {
    let theme_file_accent = if current_theme() == ThemeMode::ThemeFile {
        settings::get_custom_theme_file_accent()
    } else {
        None
    };
    let primary = settings::get_primary_accent_color();
    let accent = theme_file_accent
        .as_deref()
        .and_then(hex_to_hsla)
        .or_else(|| hex_to_hsla(&primary))
        .unwrap_or(DEFAULT_ACCENT);
    let switch_accent = theme_file_accent
        .as_deref()
        .and_then(|hex| hex_to_hsla_argb(hex, 1.0))
        .or_else(|| hex_to_hsla_argb(&primary, 1.0))
        .unwrap_or(DEFAULT_ACCENT);
    SettingsColors {
        accent,
        switch_accent,
        highlights: settings::get_highlight_colors().map(|hex| settings::hex_to_rgba(&hex)),
    }
}

/// A highlight color with its stored alpha, or `default_alpha` when none is
/// stored; the cached counterpart of [`hex_to_hsla_argb`].
fn highlight_argb(kind: HighlightColorKind, default_alpha: f32) -> Option<Hsla> {
    let (r, g, b, a) = settings_colors().highlights[kind.index()]?;
    let alpha = a.map(|a| a as f32 / 255.0).unwrap_or(default_alpha);
    Some(rgb_to_hsla(r, g, b, alpha))
}

/// A highlight color made opaque; the cached counterpart of [`hex_to_hsla`].
fn highlight_opaque(kind: HighlightColorKind) -> Option<Hsla> {
    let (r, g, b, _) = settings_colors().highlights[kind.index()]?;
    Some(rgb_to_hsla(r, g, b, 1.0))
}

/// Contrasting opaque knob for a settings switch.
pub fn settings_switch_knob(is_on: bool, enabled: bool) -> Hsla {
    resolve_switch_knob(
        settings_switch_track(is_on, enabled),
        settings_group_surface(),
        is_on,
    )
}

/// An off knob takes the group surface's own tone (near-black on dark groups,
/// white on light ones) whenever that still clears the non-text threshold on
/// its track, so the off switch reads as the dim state at a glance. A white
/// knob on the grey dark-theme off track put the brightest mass of both states
/// on the left. On knobs keep the stronger of white and near-black.
fn resolve_switch_knob(track: Hsla, surface: Hsla, is_on: bool) -> Hsla {
    let strongest = text_on(track);
    if is_on {
        return strongest;
    }
    let surface_tone = if surface.l > 0.5 {
        text_on_accent()
    } else {
        hsla(0.0, 0.0, 0.08, 1.0)
    };
    if contrast_ratio(surface_tone, track) >= CONTRAST_NON_TEXT_MIN {
        surface_tone
    } else {
        strongest
    }
}

/// Channel-name color for the active split: the accent, darkened or lightened
/// until it reads as text on `surface`.
pub fn active_split_label(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::ActiveSplitLabel,
        surface,
        accent(),
        CONTRAST_TEXT_MIN,
        qualify_by_lightness,
    )
}

/// Accent outline marking the active split where its header is not shown.
pub fn active_split_outline(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::ActiveSplitOutline,
        surface,
        accent(),
        CONTRAST_NON_TEXT_MIN,
        qualify_by_lightness,
    )
}

/// Plate background - headers, active tabs
pub fn bg_plate() -> Hsla {
    apply_window_background_transparency(
        theme_color(
            DARK_SURFACES.plate,
            LIGHT_SURFACES.plate,
            MIDNIGHT_SURFACES.plate,
            Some(PaletteSlot::BgPlate),
        ),
        0.86,
    )
}

/// Elevated background - modals, dropdowns
pub fn bg_elevated() -> Hsla {
    apply_window_background_transparency(
        theme_color(
            DARK_SURFACES.elevated,
            LIGHT_SURFACES.elevated,
            MIDNIGHT_SURFACES.elevated,
            Some(PaletteSlot::BgElevated),
        ),
        0.9,
    )
}

/// Alternating (zebra) chat row overlay, painted over the chat background and
/// under any highlight tint. Translucent so it
/// composites on top of the themed surface in both directions: lightens dark
/// themes, darkens light ones.
pub fn bg_alternate_row() -> Hsla {
    if is_light_surface() {
        hsla(0.0, 0.0, 0.0, 0.04)
    } else {
        hsla(0.0, 0.0, 1.0, 0.03)
    }
}

/// Veil over a chat row loaded from history: the chat background at an alpha
/// that keeps the text readable.
pub fn history_veil() -> Hsla {
    bg_void().alpha(0.4)
}

/// Dark's solid hover fill stays one step above its `bg_elevated`.
const DARK_HOVER: Hsla = hsla(0.0, 0.0, 0.17, 1.0);
const MIDNIGHT_HOVER: Hsla = hsla(240.0 / 360.0, 0.10, 0.12, 1.0);

/// Hover state background
pub fn bg_hover() -> Hsla {
    theme_color(
        DARK_HOVER,
        hsla(0.0, 0.0, 0.95, 1.0),
        MIDNIGHT_HOVER,
        Some(PaletteSlot::BgHover),
    )
}

/// Primary text - highest contrast
pub fn text_primary() -> Hsla {
    if let Some(color) = primary_text_override() {
        return color;
    }
    inherited_text_primary()
}

/// Theme text color before the optional user override.
pub fn inherited_text_primary() -> Hsla {
    theme_color_dark_midnight(
        DARK_TEXT_PRIMARY,
        LIGHT_TEXT_PRIMARY,
        Some(PaletteSlot::TextPrimary),
    )
}

/// High-contrast foreground for interactive chrome such as buttons, icons,
/// and navigation labels. This remains just below primary body text so the
/// hierarchy is visible without making controls look disabled on dark themes.
pub fn interactive_foreground() -> Hsla {
    if let Some(color) = primary_text_override() {
        return color;
    }

    match current_theme() {
        ThemeMode::Dark | ThemeMode::Midnight => hsla(0.0, 0.0, 0.92, 1.0),
        ThemeMode::Light => hsla(0.0, 0.0, 0.16, 1.0),
        ThemeMode::Custom | ThemeMode::ThemeFile => text_primary(),
    }
}

fn primary_text_override() -> Option<Hsla> {
    let key = theme_cache_key();
    PRIMARY_TEXT_OVERRIDE_CACHE.with(|cache| {
        if let Some((cached_key, color)) = cache.get()
            && cached_key == key
        {
            return color;
        }

        let color = settings::get_primary_text_color()
            .as_deref()
            .and_then(hex_to_hsla);
        cache.set(Some((key, color)));
        color
    })
}

/// Secondary text - medium emphasis
pub fn text_secondary() -> Hsla {
    theme_color_dark_midnight(
        hsla(0.0, 0.0, 0.75, 1.0),
        hsla(0.0, 0.0, 0.34, 1.0),
        Some(PaletteSlot::TextSecondary),
    )
}

/// A fixed semantic color's light- and dark-surface variants.
struct SurfacePair {
    light: Hsla,
    dark: Hsla,
}

impl SurfacePair {
    /// The variant for colors drawn on the app surfaces.
    fn resolve(&self) -> Hsla {
        self.resolve_on(bg_surface())
    }

    /// Classifies by the background the color is painted on rather than the
    /// [`ThemeMode`], so a light custom palette or theme file gets the variant
    /// tuned for light backgrounds. Luminance decides, as it does for text on
    /// a fill; HSL lightness would call a saturated blue light.
    fn resolve_on(&self, background: Hsla) -> Hsla {
        if text_on_aa(background).l == 0.0 {
            self.light
        } else {
            self.dark
        }
    }
}

const TEXT_TERTIARY: SurfacePair = SurfacePair {
    light: hsla(0.0, 0.0, 0.42, 1.0),
    dark: hsla(0.0, 0.0, 0.64, 1.0),
};

/// Tertiary text - lower emphasis
pub fn text_tertiary() -> Hsla {
    TEXT_TERTIARY.resolve()
}

/// Muted text - lowest emphasis (timestamps, disabled)
///
/// Light is 43% gray: 4.59:1 on `bg_hover`, 4.69:1 on `bg_void` and 4.91:1 on
/// `bg_plate`, all above WCAG AA for normal text.
///
/// Dark is lighter than Midnight because its surfaces are: 58% gray keeps AA
/// up to Dark's `bg_hover`.
pub fn text_muted() -> Hsla {
    theme_color(
        DARK_TEXT_MUTED,
        hsla(0.0, 0.0, 0.43, 1.0),
        hsla(0.0, 0.0, 0.52, 1.0),
        Some(PaletteSlot::TextMuted),
    )
}

const DARK_TEXT_MUTED: Hsla = hsla(0.0, 0.0, 0.58, 1.0);

/// Text on accent color backgrounds
pub fn text_on_accent() -> Hsla {
    hsla(0.0, 0.0, 1.0, 1.0)
}

/// White or near-black, whichever reads better on a solid `background`.
pub fn text_on(background: Hsla) -> Hsla {
    let light = text_on_accent();
    let dark = hsla(0.0, 0.0, 0.08, 1.0);
    if contrast_ratio(light, background) >= contrast_ratio(dark, background) {
        light
    } else {
        dark
    }
}

/// Readable foreground for text on the current accent.
///
/// Unlike [`text_on_accent`] (always white, ~3.1:1 on the default accent),
/// this picks white or black by contrast. Pure black is intentional here: it
/// guarantees 4.5:1 normal-text contrast for every opaque accent, including
/// the narrow luminance band where white and a decorative near-black would
/// both fall just below AA.
pub fn text_on_accent_contrast() -> Hsla {
    text_on_aa(accent())
}

pub fn text_on_aa(background: Hsla) -> Hsla {
    let light = text_on_accent();
    let dark = hsla(0.0, 0.0, 0.0, 1.0);
    if contrast_ratio(light, background) >= contrast_ratio(dark, background) {
        light
    } else {
        dark
    }
}

/// Modal scrim painted behind dialogs and overlays.
///
/// One theme-aware token replacing the black 0.5/0.55/0.6/0.7 and
/// `bg_void().opacity(0.5)` backdrops: lighter on light surfaces so the dimmed
/// content stays recognizable.
pub fn backdrop() -> Hsla {
    if is_light_surface() {
        hsla(0.0, 0.0, 0.0, 0.4)
    } else {
        hsla(0.0, 0.0, 0.0, 0.6)
    }
}

/// Black alpha of [`hover_surface`] on light surfaces.
const LIGHT_HOVER_WASH: f32 = 0.05;

/// Hover wash for interactive rows and buttons.
///
/// A translucent overlay rather than a solid fill, so it stays visible on any
/// surface. Hovering with `bg_elevated()` is invisible in Light, where it
/// equals `bg_surface()`.
pub fn hover_surface() -> Hsla {
    if is_light_surface() {
        hsla(0.0, 0.0, 0.0, LIGHT_HOVER_WASH)
    } else {
        hsla(0.0, 0.0, 1.0, 0.06)
    }
}

/// Pressed/active wash, one step stronger than [`hover_surface`].
pub fn pressed_surface() -> Hsla {
    pressed_wash(is_light_surface())
}

fn pressed_wash(light_surface: bool) -> Hsla {
    if light_surface {
        hsla(0.0, 0.0, 0.0, 0.10)
    } else {
        hsla(0.0, 0.0, 1.0, 0.10)
    }
}

/// Every state colour of one button treatment, defined once here so the
/// shared button (`components::ui::Button`) never decides a colour itself.
///
/// The foreground holds for all three fills: a label or icon never changes
/// colour while the pointer moves over or presses the control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlColors {
    pub fill: Hsla,
    pub hover_fill: Hsla,
    pub pressed_fill: Hsla,
    pub border: Hsla,
    pub foreground: Hsla,
}

/// Lightness step from a filled button's rest fill to its hover fill.
/// On dark surfaces it matches [`accent_hover`].
const FILL_HOVER_STEP: f32 = 0.05;
/// Lightness step from a filled button's rest fill to its pressed fill.
const FILL_PRESSED_STEP: f32 = 0.10;

/// Accent-filled call to action.
pub fn primary_control() -> ControlColors {
    filled_control(opaque_composite(bg_surface(), accent()), is_light_surface())
}

/// Destructive call to action.
pub fn danger_control() -> ControlColors {
    filled_control(signal_red(), is_light_surface())
}

/// Outlined neutral button. The washes are translucent, so hover and press
/// read the same over whatever opaque surface the button sits on.
pub fn secondary_control() -> ControlColors {
    neutral_control(border())
}

/// Chromeless button that shows a wash only on hover and press.
pub fn ghost_control() -> ControlColors {
    neutral_control(gpui::transparent_black())
}

/// A secondary or ghost button whose panel or mode is currently on (an open
/// menu, a shown pinned message). Its foreground keeps the accent hue and is
/// qualified against all three accent washes over the app surface.
pub fn selected_control() -> ControlColors {
    selected_control_on(bg_surface(), accent(), accent_text())
}

/// A disabled button. Filled variants trade their colour for a neutral fill,
/// outlined and chromeless ones keep no fill; the muted foreground still
/// clears 4.5:1 so the label stays readable.
pub fn disabled_control(filled: bool) -> ControlColors {
    let surface = bg_surface();
    disabled_control_on(
        surface,
        surface.l > 0.5,
        filled,
        text_muted(),
        border_subtle(),
    )
}

fn disabled_control_on(
    surface: Hsla,
    light_surface: bool,
    filled: bool,
    muted: Hsla,
    border: Hsla,
) -> ControlColors {
    let fill = if filled {
        opaque_composite(surface, pressed_wash(light_surface))
    } else {
        gpui::transparent_black()
    };
    let reads_on = if filled { fill } else { surface };
    let foreground = contrast_token(
        ContrastRole::DisabledForeground,
        reads_on,
        muted,
        CONTRAST_TEXT_MIN,
        qualify_text,
    );
    ControlColors {
        fill,
        hover_fill: fill,
        pressed_fill: fill,
        border,
        foreground,
    }
}

fn neutral_control(border: Hsla) -> ControlColors {
    ControlColors {
        fill: gpui::transparent_black(),
        hover_fill: hover_surface(),
        pressed_fill: pressed_surface(),
        border,
        foreground: interactive_foreground(),
    }
}

/// Rest, hover and pressed fills around one fixed foreground.
///
/// The foreground is whichever of black and white reads better on the rest
/// fill, so it clears 4.5:1 there. Hover lightens on dark surfaces (as
/// [`accent_hover`] always did) and darkens on light ones; press darkens. A
/// step that would cost the foreground its 4.5:1, run off the lightness
/// range or (for press) land on the hover fill goes the other way, which only
/// raises the contrast.
fn filled_control(rest: Hsla, light_surface: bool) -> ControlColors {
    let fill = Hsla { a: 1.0, ..rest };
    let foreground = text_on_aa(fill);
    let hover_step = if light_surface {
        -FILL_HOVER_STEP
    } else {
        FILL_HOVER_STEP
    };
    let hover_fill = step_fill(fill, hover_step, foreground, None);
    ControlColors {
        fill,
        hover_fill,
        pressed_fill: step_fill(fill, -FILL_PRESSED_STEP, foreground, Some(hover_fill)),
        border: gpui::transparent_black(),
        foreground,
    }
}

/// `fill` moved by `step` lightness, or by a shorter step in the same
/// direction when the full one would cost `foreground` its 4.5:1 (a black
/// label on the default accent allows only part of the press step), or by
/// the full step the other way when no step in that direction keeps it. A
/// candidate equal to `avoid` (the hover fill, when stepping for press) is
/// skipped, so pressing always changes the fill.
fn step_fill(fill: Hsla, step: f32, foreground: Hsla, avoid: Option<Hsla>) -> Hsla {
    for fraction in [1.0, 0.75, 0.5] {
        let candidate = Hsla {
            l: fill.l + step * fraction,
            ..fill
        };
        if (0.0..=1.0).contains(&candidate.l)
            && avoid.is_none_or(|avoid| (avoid.l - candidate.l).abs() > 1e-4)
            && contrast_ratio(foreground, candidate) >= CONTRAST_TEXT_MIN
        {
            return candidate;
        }
    }
    Hsla {
        l: (fill.l - step).clamp(0.0, 1.0),
        ..fill
    }
}

fn selected_control_on(surface: Hsla, accent: Hsla, accent_text: Hsla) -> ControlColors {
    let wash = |alpha: f32| Hsla { a: alpha, ..accent };
    let (fill, hover_fill, pressed_fill) = (wash(0.12), wash(0.18), wash(0.24));
    // The pressed wash sits furthest from the surface; the walk away from it
    // keeps the rest and hover washes readable too, and the check below
    // falls back to black or white when the walk cannot.
    let pressed_on_surface = opaque_composite(surface, pressed_fill);
    let qualified = contrast_token(
        ContrastRole::SelectedForeground,
        pressed_on_surface,
        accent_text,
        CONTRAST_TEXT_MIN,
        qualify_text,
    );
    ControlColors {
        fill,
        hover_fill,
        pressed_fill,
        border: gpui::transparent_black(),
        foreground: readable_on_all(surface, qualified, [fill, hover_fill, pressed_fill]),
    }
}

/// `qualified` when it clears 4.5:1 on every one of `fills` composited over
/// `surface`, otherwise whichever of black and white reads better on the
/// weakest of them.
fn readable_on_all(surface: Hsla, qualified: Hsla, fills: [Hsla; 3]) -> Hsla {
    let states = fills.map(|state| opaque_composite(surface, state));
    let weakest = |color: Hsla| {
        states
            .iter()
            .map(|state| contrast_ratio(color, *state))
            .fold(f32::INFINITY, f32::min)
    };
    if weakest(qualified) >= CONTRAST_TEXT_MIN {
        qualified
    } else {
        let (black, white) = (hsla(0.0, 0.0, 0.0, 1.0), hsla(0.0, 0.0, 1.0, 1.0));
        if weakest(black) >= weakest(white) {
            black
        } else {
            white
        }
    }
}

/// Alpha of a tinted chip's wash at rest, on hover and pressed (hover and
/// pressed only for chip buttons).
pub const CHIP_WASH_ALPHAS: [f32; 3] = [0.14, 0.22, 0.30];

/// Label colour of a chip tinted with `ink`: `preferred` (the tone's text
/// colour) with its lightness walked until it clears 4.5:1 on all three of
/// the tone's washes over the app surface. `rest_fill` replaces the rest wash
/// for a chip with an opaque fill of its own.
pub fn chip_foreground(ink: Hsla, preferred: Hsla, rest_fill: Option<Hsla>) -> Hsla {
    chip_foreground_on(bg_surface(), ink, preferred, rest_fill)
}

fn chip_foreground_on(surface: Hsla, ink: Hsla, preferred: Hsla, rest_fill: Option<Hsla>) -> Hsla {
    let [rest, hover, pressed] = CHIP_WASH_ALPHAS.map(|alpha| ink.opacity(alpha));
    let fills = [rest_fill.unwrap_or(rest), hover, pressed];
    // The pressed wash differs most from the surface; qualify there first.
    let qualified = qualify_text(
        preferred,
        opaque_composite(surface, pressed),
        CONTRAST_TEXT_MIN,
    );
    readable_on_all(surface, qualified, fills)
}

/// `preferred` with its lightness walked away from `surface` until it clears
/// `minimum`, or black or white when no lightness of its hue does.
fn qualify_text(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    let walked = qualify_by_lightness(preferred, surface, minimum);
    if contrast_ratio(walked, surface) >= minimum {
        walked
    } else {
        text_on_aa(surface)
    }
}

/// White at an arbitrary alpha — general-purpose token replacing the many
/// hand-written `hsla(0.0, 0.0, 1.0, X)` literals scattered across settings
/// sections (selected-chip subtext, swatch-border hover/idle rings, etc).
/// Use `text_on_accent()` directly for the fully-opaque (alpha 1.0) case.
pub fn white_alpha(alpha: f32) -> Hsla {
    hsla(0.0, 0.0, 1.0, alpha)
}

/// Standard border
pub fn border() -> Hsla {
    theme_color(
        DARK_BORDER,
        LIGHT_BORDER,
        MIDNIGHT_BORDER,
        Some(PaletteSlot::Border),
    )
}

/// The lightest values that keep Dark's rules visible on every Dark fill up
/// to `bg_hover` (hovered rows draw rules too): `border` clears
/// [`CONTRAST_RULE_MIN`] there, `border_subtle` clears
/// [`CONTRAST_SUBTLE_RULE_MIN`].
const DARK_BORDER: Hsla = hsla(240.0 / 360.0, 0.04, 0.28, 1.0);
const DARK_BORDER_SUBTLE: Hsla = hsla(240.0 / 360.0, 0.04, 0.23, 1.0);
const LIGHT_BORDER: Hsla = hsla(0.0, 0.0, 0.72, 1.0);
const MIDNIGHT_BORDER: Hsla = hsla(240.0 / 360.0, 0.10, 0.24, 1.0);

/// Subtle border - dividers
pub fn border_subtle() -> Hsla {
    match current_theme() {
        ThemeMode::Dark => DARK_BORDER_SUBTLE,
        ThemeMode::Light => hsla(0.0, 0.0, 0.84, 1.0),
        ThemeMode::Midnight => hsla(240.0 / 360.0, 0.08, 0.17, 1.0),
        ThemeMode::Custom => cached_palette().border_subtle,
        ThemeMode::ThemeFile => {
            if is_light_surface() {
                hsla(0.0, 0.0, 0.84, 1.0)
            } else {
                hsla(240.0 / 360.0, 0.04, 0.12, 1.0)
            }
        }
    }
}

/// Default accent color (fallback)
const DEFAULT_ACCENT: Hsla = Hsla {
    h: 237.0 / 360.0,
    s: 1.0,
    l: 0.75,
    a: 1.0,
};

/// Primary accent color - reads from settings
/// Fill of the area a new or dropped split will take.
pub fn split_preview_fill() -> Hsla {
    accent().opacity(0.18)
}

/// Outline of the area a new or dropped split will take.
pub fn split_preview_border() -> Hsla {
    accent().opacity(0.85)
}

pub fn accent() -> Hsla {
    settings_colors().accent
}

/// Accent for text and glyphs drawn directly on the app surfaces.
///
/// Accents range from near black to pastel (the default is only about 3.1:1 on
/// white, a deep purple about 3:1 on Dark), so this is the accent's
/// [`nearest_lightness`] at WCAG AA against `bg_hover`, the surface text sits
/// on that is closest to it. An accent that already clears it, as the default
/// does on Dark and Midnight, is returned unchanged.
pub fn accent_text() -> Hsla {
    accent_text_on(accent(), bg_hover())
}

fn accent_text_on(accent: Hsla, hover: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::AccentText,
        hover,
        accent,
        CONTRAST_TEXT_MIN,
        nearest_lightness,
    )
}

/// Accent hover state - lighter than accent
pub fn accent_hover() -> Hsla {
    lighten_hsla(accent(), 0.05)
}

/// Accent with transparency (for subtle backgrounds)
pub fn accent_transparent(alpha: f32) -> Hsla {
    let mut color = accent();
    color.a = alpha;
    color
}

const LINK: SurfacePair = SurfacePair {
    light: hsla(221.0 / 360.0, 0.83, 0.53, 1.0),
    dark: hsla(213.0 / 360.0, 0.94, 0.68, 1.0),
};

const OPENED_LINK: SurfacePair = SurfacePair {
    light: hsla(275.0 / 360.0, 0.65, 0.40, 1.0),
    dark: hsla(275.0 / 360.0, 0.72, 0.76, 1.0),
};

const SIGNAL_GREEN: SurfacePair = SurfacePair {
    light: hsla(0.39, 0.70, 0.31, 1.0),
    dark: hsla(0.40, 0.72, 0.52, 1.0),
};

const SIGNAL_RED: SurfacePair = SurfacePair {
    light: hsla(0.0, 0.72, 0.48, 1.0),
    dark: hsla(0.0, 0.84, 0.62, 1.0),
};

const SIGNAL_YELLOW: SurfacePair = SurfacePair {
    light: hsla(0.10, 0.82, 0.34, 1.0),
    dark: hsla(0.12, 0.88, 0.60, 1.0),
};

/// Link color (info blue)
///
/// Links are painted on the chat background, so they classify by it.
pub fn link() -> Hsla {
    LINK.resolve_on(bg_void())
}

/// A link launched from Echo during this session; kept legible in both themes.
pub fn opened_link() -> Hsla {
    OPENED_LINK.resolve_on(bg_void())
}

/// Success color
pub fn signal_green() -> Hsla {
    SIGNAL_GREEN.resolve()
}

/// Error/Live indicator color
pub fn signal_red() -> Hsla {
    SIGNAL_RED.resolve()
}

/// Windows 11 close button hover color (#C42B1C)
pub fn signal_red_close() -> Hsla {
    hsla(0.98, 0.77, 0.44, 1.0)
}

/// Windows 11 close button active/pressed color (#861a10)
pub fn signal_red_close_active() -> Hsla {
    hsla(0.02, 0.80, 0.30, 1.0)
}

/// Warning color
pub fn signal_yellow() -> Hsla {
    SIGNAL_YELLOW.resolve()
}

/// Success color (alias for signal_green)
#[inline]
pub fn success() -> Hsla {
    signal_green()
}

/// Error color (alias for signal_red)
#[inline]
pub fn error() -> Hsla {
    signal_red()
}

/// Warning color (alias for signal_yellow)
#[inline]
pub fn warning() -> Hsla {
    signal_yellow()
}

/// Scroll-map marker color from a configured highlight color: a fixed
/// lightness and alpha per theme so every marker reads at the same weight.
fn scroll_marker_highlight(kind: HighlightColorKind, fallback_h: f32) -> Hsla {
    if let Some(mut color) = highlight_opaque(kind) {
        match current_theme() {
            ThemeMode::Light => {
                color.s = color.s.min(0.4);
                color.l = 0.85;
                color.a = 0.5;
            }
            ThemeMode::Dark | ThemeMode::Midnight | ThemeMode::Custom | ThemeMode::ThemeFile => {
                color.s = color.s.min(0.5);
                color.l = 0.25;
                color.a = 0.3;
            }
        }
        color
    } else {
        hsla(fallback_h, 0.5, 0.25, 0.3)
    }
}

// The `highlight_*` family colors scroll-map markers; the `*_bg` / `*_border`
// family below tints and borders the chat rows themselves.

/// Mention scroll-map marker.
pub fn highlight_mention() -> Hsla {
    scroll_marker_highlight(HighlightColorKind::Mention, 0.58)
}

/// Whisper scroll-map marker.
pub fn highlight_whisper() -> Hsla {
    scroll_marker_highlight(HighlightColorKind::Whisper, 0.74)
}

/// Subscription scroll-map marker.
pub fn highlight_subscription() -> Hsla {
    scroll_marker_highlight(HighlightColorKind::Subscription, 0.74)
}

/// First-message scroll-map marker.
pub fn highlight_first_message() -> Hsla {
    scroll_marker_highlight(HighlightColorKind::FirstMessage, 0.38)
}

/// Announcement scroll-map marker.
pub fn highlight_announcement() -> Hsla {
    theme_color_dark_midnight(hsla(0.12, 0.5, 0.35, 0.3), hsla(0.12, 0.4, 0.85, 0.5), None)
}

/// Raid scroll-map marker.
pub fn highlight_raid() -> Hsla {
    theme_color_dark_midnight(hsla(0.55, 0.5, 0.35, 0.3), hsla(0.55, 0.4, 0.85, 0.5), None)
}

/// Watch-streak scroll-map marker.
pub fn highlight_watchstreak() -> Hsla {
    scroll_marker_highlight(HighlightColorKind::WatchStreak, 0.10)
}

/// Whisper message background
pub fn whisper_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Whisper, highlight_alpha::WHISPER)
        .unwrap_or_else(|| hsla(0.75, 0.6, 0.3, highlight_alpha::WHISPER))
}

/// Whisper message border
pub fn whisper_border() -> Hsla {
    highlight_opaque(HighlightColorKind::Whisper).unwrap_or_else(|| hsla(0.75, 0.6, 0.5, 1.0))
}

/// Mention highlight background - reads from settings
pub fn mention_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Mention, highlight_alpha::MENTION)
        .unwrap_or_else(|| hsla(0.97, 0.6, 0.35, highlight_alpha::MENTION))
}

/// Mention highlight border - same color as background but full opacity
pub fn mention_border() -> Hsla {
    highlight_opaque(HighlightColorKind::Mention).unwrap_or_else(|| hsla(0.97, 0.6, 0.35, 1.0))
}

/// First message background
pub fn first_message_bg() -> Hsla {
    highlight_argb(
        HighlightColorKind::FirstMessage,
        highlight_alpha::FIRST_MESSAGE,
    )
    .unwrap_or_else(|| hsla(0.38, 0.7, 0.45, highlight_alpha::FIRST_MESSAGE))
}

/// First message border
pub fn first_message_border() -> Hsla {
    highlight_opaque(HighlightColorKind::FirstMessage).unwrap_or_else(|| hsla(0.38, 0.7, 0.45, 1.0))
}

/// Reply-thread highlight background
pub fn thread_highlight_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Thread, highlight_alpha::REPLY_THREAD)
        .unwrap_or_else(|| hsla(0.06, 0.5, 0.35, highlight_alpha::REPLY_THREAD))
}

/// Reply-thread highlight border
pub fn thread_highlight_border() -> Hsla {
    highlight_opaque(HighlightColorKind::Thread).unwrap_or_else(|| hsla(0.06, 0.5, 0.35, 1.0))
}

/// Highlighted message background (filter/keyword highlight, similarity, etc.)
pub fn highlighted_message_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Phrase, highlight_alpha::HIGHLIGHTED)
        .unwrap_or_else(|| hsla(0.12, 0.9, 0.55, highlight_alpha::HIGHLIGHTED))
}

/// Channel-point redemption background (teal)
pub fn redeem_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Redeem, highlight_alpha::REDEEMED)
        .unwrap_or_else(|| hsla(0.52, 0.67, 0.33, highlight_alpha::REDEEMED))
}

/// Self-message background (blue)
pub fn self_message_bg() -> Hsla {
    highlight_argb(
        HighlightColorKind::SelfMessage,
        highlight_alpha::SELF_MESSAGE,
    )
    .unwrap_or_else(|| hsla(0.58, 1.0, 0.43, highlight_alpha::SELF_MESSAGE))
}

/// Self-message border (blue, opaque)
pub fn self_message_border() -> Hsla {
    highlight_opaque(HighlightColorKind::SelfMessage).unwrap_or_else(|| hsla(0.58, 1.0, 0.43, 1.0))
}

/// Elevated / Hype Chat background (amber)
pub fn elevated_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Elevated, highlight_alpha::ELEVATED)
        .unwrap_or_else(|| hsla(0.1, 1.0, 0.63, highlight_alpha::ELEVATED))
}

/// Elevated / Hype Chat border (amber, opaque)
pub fn elevated_border() -> Hsla {
    highlight_opaque(HighlightColorKind::Elevated).unwrap_or_else(|| hsla(0.1, 1.0, 0.63, 1.0))
}

/// Subscription message background
pub fn subscription_bg() -> Hsla {
    highlight_argb(
        HighlightColorKind::Subscription,
        highlight_alpha::SUBSCRIPTION,
    )
    .unwrap_or_else(|| hsla(0.75, 0.6, 0.5, highlight_alpha::SUBSCRIPTION))
}

/// Subscription message border
pub fn subscription_border() -> Hsla {
    highlight_opaque(HighlightColorKind::Subscription).unwrap_or_else(|| hsla(0.75, 0.6, 0.5, 1.0))
}

/// Raid message background
pub fn raid_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Raid, highlight_alpha::HIGHLIGHTED)
        .unwrap_or_else(|| hsla(0.75, 0.6, 0.5, highlight_alpha::HIGHLIGHTED))
}

/// Bits badge background
pub fn bits_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Bits, highlight_alpha::HIGHLIGHTED)
        .unwrap_or_else(|| hsla(0.12, 0.9, 0.55, highlight_alpha::HIGHLIGHTED))
}

/// Announcement background (default; see [`announcement_bg_for`] for Helix color variants)
pub fn announcement_bg() -> Hsla {
    highlight_argb(
        HighlightColorKind::Announcement,
        highlight_alpha::ANNOUNCEMENT,
    )
    .unwrap_or_else(|| hsla(0.85, 1.0, 0.7, highlight_alpha::ANNOUNCEMENT))
}

/// Announcement background for a specific Helix announcement color variant.
///
/// Maps the `msg-param-color` tag (PRIMARY/BLUE/GREEN/ORANGE/PURPLE) to
/// distinct highlight colors; PRIMARY falls back to the configured
/// announcement color.
pub fn announcement_bg_for(variant: Option<&str>) -> Hsla {
    let hex = match variant.map(|v| v.trim().to_ascii_uppercase()).as_deref() {
        Some("BLUE") => "#6694FF",
        Some("GREEN") => "#60FF60",
        Some("ORANGE") => "#E9D200",
        Some("PURPLE") => "#FF66ED",
        _ => return announcement_bg(),
    };
    hex_to_hsla_argb(hex, highlight_alpha::ANNOUNCEMENT).unwrap_or_else(announcement_bg)
}

/// Watch streak background
pub fn watchstreak_bg() -> Hsla {
    highlight_argb(
        HighlightColorKind::WatchStreak,
        highlight_alpha::WATCH_STREAK,
    )
    .unwrap_or_else(|| hsla(0.10, 0.9, 0.55, highlight_alpha::WATCH_STREAK))
}

/// Watch streak border
pub fn watchstreak_border() -> Hsla {
    highlight_opaque(HighlightColorKind::WatchStreak).unwrap_or_else(|| hsla(0.10, 0.9, 0.55, 1.0))
}

/// Phrase highlight background (muted red)
pub fn phrase_bg() -> Hsla {
    highlight_argb(HighlightColorKind::Phrase, highlight_alpha::PHRASE)
        .unwrap_or_else(|| hsla(0.98, 0.34, 0.37, highlight_alpha::PHRASE))
}

pub fn custom_highlight_bg(color: Option<&str>) -> Option<Hsla> {
    color
        .and_then(|color| hex_to_hsla_argb(color, highlight_alpha::PHRASE))
        .or_else(|| Some(phrase_bg()))
}

/// AutoMod-held message background. Honors any explicit alpha in
/// `automod_highlight_color`; the default `#404040` grey renders as a
/// semi-transparent wash so caught text stays legible.
pub fn automod_bg() -> Hsla {
    highlight_argb(HighlightColorKind::AutoMod, highlight_alpha::AUTOMOD)
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.25, highlight_alpha::AUTOMOD))
}

/// AutoMod-held message left border: the configured grey at a stronger,
/// near-opaque alpha so the bar reads distinctly from the row wash.
pub fn automod_border() -> Hsla {
    let mut border =
        highlight_opaque(HighlightColorKind::AutoMod).unwrap_or_else(|| hsla(0.0, 0.0, 0.35, 1.0));
    border.a = 0.85;
    border
}

/// Suspicious-user ("low trust") row background. Restricted users get a red
/// wash; monitored users a softer amber — both distinct from the AutoMod grey.
/// Translucent so a single value composites acceptably in light and dark.
pub fn low_trust_bg(restricted: bool) -> Hsla {
    if restricted {
        hsla(0.0, 0.65, 0.45, 0.20)
    } else {
        hsla(0.09, 0.75, 0.5, 0.16)
    }
}

/// Suspicious-user ("low trust") left border, matching [`low_trust_bg`].
pub fn low_trust_border(restricted: bool) -> Hsla {
    if restricted {
        hsla(0.0, 0.7, 0.5, 0.9)
    } else {
        hsla(0.09, 0.8, 0.55, 0.85)
    }
}

pub fn custom_highlight_border(color: Option<&str>) -> Option<Hsla> {
    color.and_then(hex_to_hsla).or_else(|| Some(warning()))
}

/// WCAG 2.x minimum contrast ratio for focus indicators, the selection rail,
/// chevrons, and other boundaries that carry meaning on their own.
pub const CONTRAST_NON_TEXT_MIN: f32 = 3.0;

/// WCAG AA minimum for normal-size text.
pub const CONTRAST_TEXT_MIN: f32 = 4.5;

/// Minimum contrast for a purely structural 1px rule.
///
/// Rules separate content that is already labelled, so they are deliberately
/// held below [`CONTRAST_NON_TEXT_MIN`]: a subsection divider forced to 3:1
/// reads as a bright bar rather than a hairline. This floor only guarantees the
/// line never disappears into an adversarial custom palette.
pub const CONTRAST_RULE_MIN: f32 = 1.45;

/// Minimum contrast for the subtle rules that fence a settings group body.
pub const CONTRAST_SUBTLE_RULE_MIN: f32 = 1.2;

/// WCAG relative luminance of a color, ignoring its alpha channel.
pub fn relative_luminance(color: Hsla) -> f32 {
    #[inline]
    fn linearize(channel: f32) -> f32 {
        if channel <= 0.03928 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    }

    let rgba = Rgba::from(color);
    0.2126 * linearize(rgba.r) + 0.7152 * linearize(rgba.g) + 0.0722 * linearize(rgba.b)
}

/// WCAG contrast ratio (1.0 ..= 21.0) between two colors, ignoring alpha.
pub fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let (first, second) = (relative_luminance(a), relative_luminance(b));
    let (lighter, darker) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

/// Which settings token a memo slot holds. Doubles as the slot index, so each
/// role keeps its own most-recent (surface, preferred) resolution.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContrastRole {
    FocusRing = 0,
    SelectionRail = 1,
    Rule = 2,
    SubtleRule = 3,
    ActiveSplitLabel = 4,
    ActiveSplitOutline = 5,
    AccentText = 6,
    GroupBorder = 7,
    SelectionForeground = 8,
    SwitchOnTrack = 9,
    SwitchDisabledOnTrack = 10,
    SwitchOffTrack = 11,
    SwitchDisabledTrack = 12,
    SwitchAccentOnTrack = 13,
    SwitchAccentDisabledOnTrack = 14,
    SelectedForeground = 15,
    DisabledForeground = 16,
}

const CONTRAST_ROLE_COUNT: usize = 17;

#[derive(Clone, Copy)]
struct ContrastToken {
    key: ThemeCacheKey,
    surface: Hsla,
    preferred: Hsla,
    resolved: Hsla,
}

thread_local! {
    /// Direct-mapped memo, one slot per [`ContrastRole`].
    ///
    /// The theme cache key is an atomic pair, so a hit costs two relaxed loads
    /// and never takes the settings mutex. Each slot also compares the surface
    /// and preferred color, because callers pass surfaces that are not part of
    /// that key.
    static CONTRAST_TOKENS: Cell<[Option<ContrastToken>; CONTRAST_ROLE_COUNT]> =
        const { Cell::new([None; CONTRAST_ROLE_COUNT]) };
}

fn contrast_token(
    role: ContrastRole,
    surface: Hsla,
    preferred: Hsla,
    minimum: f32,
    resolve: fn(Hsla, Hsla, f32) -> Hsla,
) -> Hsla {
    let key = theme_cache_key();
    let slot = role as usize;

    if let Some(entry) = CONTRAST_TOKENS.with(|cache| cache.get()[slot])
        && entry.key == key
        && entry.surface == surface
        && entry.preferred == preferred
    {
        return entry.resolved;
    }

    let resolved = resolve(preferred, surface, minimum);
    CONTRAST_TOKENS.with(|cache| {
        let mut slots = cache.get();
        slots[slot] = Some(ContrastToken {
            key,
            surface,
            preferred,
            resolved,
        });
        cache.set(slots);
    });
    resolved
}

/// Substitute a readable foreground when `preferred` (usually a custom accent)
/// cannot clear `minimum` against `surface`.
fn qualify_by_substitution(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    for candidate in [preferred, interactive_foreground(), text_primary()] {
        if contrast_ratio(candidate, surface) >= minimum {
            return candidate;
        }
    }
    if relative_luminance(surface) > 0.18 {
        hsla(0.0, 0.0, 0.0, 1.0)
    } else {
        hsla(0.0, 0.0, 1.0, 1.0)
    }
}

/// Keep a rule's own hue/saturation and walk its lightness away from the
/// surface until it clears `minimum`.
///
/// Substituting a text color here would turn every divider into a bar; nudging
/// lightness keeps the line reading as chrome.
fn qualify_by_lightness(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    let mut rule = preferred;
    let away_from_surface = if surface.l > 0.5 { -0.04 } else { 0.04 };
    for _ in 0..16 {
        if contrast_ratio(rule, surface) >= minimum {
            return rule;
        }
        let next = (rule.l + away_from_surface).clamp(0.0, 1.0);
        if (next - rule.l).abs() < f32::EPSILON {
            break;
        }
        rule.l = next;
    }
    rule
}

fn qualify_switch_track(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    let candidate = qualify_by_lightness(preferred, surface, minimum);
    if contrast_ratio(candidate, surface) >= minimum {
        candidate
    } else {
        text_on_aa(surface)
    }
}

/// Model nearest-byte framebuffer conversion and truncating color exports.
fn quantized_switch_color(color: Hsla, round: bool) -> Hsla {
    let color = Rgba::from(color);
    let channel = |value: f32| {
        let scaled = value.clamp(0.0, 1.0) * 255.0;
        (if round {
            scaled.round()
        } else {
            scaled.floor()
        }) / 255.0
    };
    Hsla::from(Rgba {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
        a: 1.0,
    })
}

fn switch_track_meets_contrast(track: Hsla, surface: Hsla, minimum: f32) -> bool {
    contrast_ratio(track, surface) >= minimum
        && [true, false].into_iter().all(|round| {
            contrast_ratio(
                quantized_switch_color(track, round),
                quantized_switch_color(surface, round),
            ) >= minimum
        })
}

/// At fixed hue/saturation, luminance is monotonic in HSL lightness. Retain
/// each boundary's valid side in float and 8-bit space, then choose the
/// smallest lightness change. No extra hue/saturation change or margin.
fn minimal_switch_lightness(preferred: Hsla, surface: Hsla, minimum: f32) -> Option<Hsla> {
    if switch_track_meets_contrast(preferred, surface, minimum) {
        return Some(preferred);
    }
    let mut closest: Option<Hsla> = None;
    for endpoint in [0.0, 1.0] {
        let mut valid = Hsla {
            l: endpoint,
            ..preferred
        };
        if !switch_track_meets_contrast(valid, surface, minimum) {
            continue;
        }
        let mut invalid = preferred.l;
        for _ in 0..24 {
            let candidate = Hsla {
                l: (valid.l + invalid) * 0.5,
                ..preferred
            };
            if switch_track_meets_contrast(candidate, surface, minimum) {
                valid = candidate;
            } else {
                invalid = candidate.l;
            }
        }
        if closest.is_none_or(|old| (valid.l - preferred.l).abs() < (old.l - preferred.l).abs()) {
            closest = Some(valid);
        }
    }
    closest
}

fn qualify_accent_switch_track(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    let opaque = opaque_composite(surface, preferred);
    minimal_switch_lightness(opaque, surface, minimum).unwrap_or_else(|| {
        let neutral = settings_switch_on_track(surface.l > 0.5, true);
        minimal_switch_lightness(neutral, surface, minimum)
            .unwrap_or_else(|| qualify_switch_track(neutral, surface, minimum))
    })
}

fn switch_colors_distinct(first: Hsla, second: Hsla) -> bool {
    let first_rgb = Rgba::from(first);
    let second_rgb = Rgba::from(second);
    contrast_ratio(first, second) >= 1.2
        || (first_rgb.r - second_rgb.r)
            .abs()
            .max((first_rgb.g - second_rgb.g).abs())
            .max((first_rgb.b - second_rgb.b).abs())
            >= 0.08
}

fn qualify_disabled_accent_switch_track(preferred: Hsla, surface: Hsla, minimum: f32) -> Hsla {
    let enabled = qualify_accent_switch_track(preferred, surface, minimum);
    let light = surface.l > 0.5;
    let neutral = settings_switch_on_track(light, false);
    let off = qualify_switch_track(settings_switch_off_track(light, false), surface, minimum);
    let mut muted = opaque_composite(surface, preferred);
    muted.s *= 0.25;
    // Most accents settle here. Alternate neutral lightness targets handle
    // gray/black/white accents or custom surfaces that collide with that mix.
    let lightness = [
        muted.l * 0.35 + neutral.l * 0.65,
        neutral.l,
        if light { 0.45 } else { 0.55 },
        if light { 0.18 } else { 0.88 },
        0.0,
        1.0,
    ];
    for l in lightness {
        if let Some(candidate) = minimal_switch_lightness(Hsla { l, ..muted }, surface, minimum)
            && switch_colors_distinct(candidate, enabled)
            && switch_colors_distinct(candidate, off)
        {
            return candidate;
        }
    }
    minimal_switch_lightness(neutral, surface, minimum)
        .unwrap_or_else(|| qualify_switch_track(neutral, surface, minimum))
}

/// Keyboard focus-ring color for any control painted on `surface`.
///
/// Prefers the user's accent and falls back to `interactive_foreground` and
/// then `text_primary` when a low-contrast custom accent would make the ring
/// invisible. Selection must never be signalled by color alone, so callers pair
/// this with the rail, weight, and shape treatments.
pub fn focus_ring_color(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::FocusRing,
        surface,
        accent(),
        CONTRAST_NON_TEXT_MIN,
        qualify_by_substitution,
    )
}

/// Solid selection-rail color for the current settings navigation location.
pub fn settings_selection_rail(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::SelectionRail,
        surface,
        accent(),
        CONTRAST_NON_TEXT_MIN,
        qualify_by_substitution,
    )
}

/// Opaque accent wash for the selected Settings navigation item.
///
/// Materializing the blend keeps the selected row's contrast independent of
/// its parent opacity and lets the label use an ordinary readable foreground
/// instead of white text on an arbitrary user-selected accent.
pub fn settings_selection_fill(surface: Hsla) -> Hsla {
    opaque_composite(surface, accent_transparent(0.10))
}

/// Label and icon foreground for [`settings_selection_fill`].
pub fn settings_selection_foreground(surface: Hsla) -> Hsla {
    let fill = settings_selection_fill(surface);
    contrast_token(
        ContrastRole::SelectionForeground,
        fill,
        text_primary(),
        CONTRAST_TEXT_MIN,
        qualify_by_substitution,
    )
}

/// Structural 1px rule under a settings subsection heading.
pub fn settings_rule(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::Rule,
        surface,
        border(),
        CONTRAST_RULE_MIN,
        qualify_by_lightness,
    )
}

/// Subtle top/bottom rules fencing a settings group body.
pub fn settings_group_rule(surface: Hsla) -> Hsla {
    contrast_token(
        ContrastRole::SubtleRule,
        surface,
        border_subtle(),
        CONTRAST_SUBTLE_RULE_MIN,
        qualify_by_lightness,
    )
}

/// Resolve a source-over blend to an opaque color.
///
/// Settings selection and group fills need their actual painted color for
/// contrast decisions; retaining an alpha channel would make the result depend
/// on a parent surface outside the token's contract.
fn opaque_composite(base: Hsla, overlay: Hsla) -> Hsla {
    let mut base = Rgba::from(base);
    base.a = 1.0;
    let mut overlay = Rgba::from(overlay);
    overlay.a = overlay.a.clamp(0.0, 1.0);
    let mut result = base.blend(overlay);
    result.a = 1.0;
    Hsla::from(result)
}

/// Twitch purple (for whispers, subs, raids)
pub fn twitch_purple() -> Hsla {
    hsla(0.75, 0.6, 0.5, 1.0)
}

/// Info blue (for returning chatter)
pub fn info() -> Hsla {
    hsla(0.55, 0.7, 0.55, 1.0)
}

#[cfg(test)]
mod settings_contrast_tests {
    use super::*;
    use core::prelude::v1::test;

    fn rgb(r: u8, g: u8, b: u8) -> Hsla {
        Hsla::from(Rgba {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        })
    }

    #[test]
    fn settings_switch_palette_clears_non_text_contrast_on_light_and_dark_groups() {
        // #F8F9FB is the resolved default light settings group fill; the dark
        // groups are Dark's and Midnight's surfaces.
        let light_group = rgb(248, 249, 251);
        for dark_group in [DARK_SURFACES.surface, MIDNIGHT_SURFACES.surface] {
            for (track, group) in [
                (settings_switch_on_track(true, true), light_group),
                (settings_switch_on_track(true, false), light_group),
                (settings_switch_on_track(false, true), dark_group),
                (settings_switch_on_track(false, false), dark_group),
                (settings_switch_off_track(true, true), light_group),
                (settings_switch_off_track(true, false), light_group),
                (settings_switch_off_track(false, true), dark_group),
                (settings_switch_off_track(false, false), dark_group),
            ] {
                assert!(contrast_ratio(track, group) >= CONTRAST_NON_TEXT_MIN);
                assert!(contrast_ratio(text_on(track), track) >= CONTRAST_NON_TEXT_MIN);
                for round in [true, false] {
                    assert!(
                        contrast_ratio(
                            quantized_switch_color(track, round),
                            quantized_switch_color(group, round)
                        ) >= CONTRAST_NON_TEXT_MIN
                    );
                }
            }
        }

        // The on state must remain neutral even when the accent changes.
        assert_eq!(settings_switch_on_track(true, true).s, 0.0);
        assert_eq!(settings_switch_on_track(false, true).s, 0.0);
        assert_ne!(
            settings_switch_on_track(true, true),
            settings_switch_on_track(true, false)
        );
        assert_ne!(
            settings_switch_on_track(false, true),
            settings_switch_on_track(false, false)
        );
        assert_ne!(
            settings_switch_off_track(false, true),
            settings_switch_off_track(false, false)
        );
    }

    #[test]
    fn off_switch_reads_dim_and_on_switch_reads_lit_at_a_glance() {
        use settings::SwitchOnStyle;
        let light_group = rgb(248, 249, 251);
        for surface in [
            light_group,
            DARK_SURFACES.surface,
            MIDNIGHT_SURFACES.surface,
        ] {
            let light = surface.l > 0.5;
            for enabled in [true, false] {
                let accent = DEFAULT_ACCENT;
                let on =
                    resolve_switch_track(SwitchOnStyle::Neutral, true, enabled, surface, accent);
                let off =
                    resolve_switch_track(SwitchOnStyle::Neutral, false, enabled, surface, accent);
                let on_knob = resolve_switch_knob(on, surface, true);
                let off_knob = resolve_switch_knob(off, surface, false);
                for (track, knob) in [(on, on_knob), (off, off_knob)] {
                    assert!(contrast_ratio(knob, track) >= CONTRAST_NON_TEXT_MIN);
                    for round in [true, false] {
                        assert!(
                            contrast_ratio(
                                quantized_switch_color(knob, round),
                                quantized_switch_color(track, round)
                            ) >= CONTRAST_NON_TEXT_MIN
                        );
                    }
                }
                // The off knob takes the surface's tone instead of being the
                // brightest (dark themes) or darkest (light) part of the
                // control, and the on track stands further from the surface.
                assert_eq!(off_knob.l > 0.5, light, "surface={surface:?}");
                assert!(contrast_ratio(on, surface) > contrast_ratio(off, surface));
            }
        }
        // Custom surfaces where the surface tone cannot clear 3:1 on the off
        // track fall back to the strongest knob.
        for surface in [rgb(107, 114, 128), rgb(0, 0, 220), rgb(127, 134, 255)] {
            for enabled in [true, false] {
                let off = resolve_switch_track(
                    SwitchOnStyle::Neutral,
                    false,
                    enabled,
                    surface,
                    DEFAULT_ACCENT,
                );
                let knob = resolve_switch_knob(off, surface, false);
                assert!(contrast_ratio(knob, off) >= CONTRAST_NON_TEXT_MIN);
            }
        }
    }

    #[test]
    fn opaque_selection_fill_keeps_a_normal_text_foreground_readable() {
        let surface = rgb(255, 255, 255);
        let accent = rgb(127, 134, 255).opacity(0.10);
        let fill = opaque_composite(surface, accent);
        assert_eq!(fill.a, 1.0);
        assert!(contrast_ratio(text_on(fill), fill) >= CONTRAST_TEXT_MIN);
    }

    #[test]
    fn primary_accent_foreground_clears_aa_for_light_dark_and_mid_luminance_accents() {
        for accent in [
            rgb(127, 134, 255),
            rgb(24, 54, 128),
            rgb(230, 195, 60),
            rgb(117, 117, 117),
        ] {
            assert!(contrast_ratio(text_on_aa(accent), accent) >= CONTRAST_TEXT_MIN);
        }
    }

    #[test]
    fn all_switch_states_remain_visible_on_custom_surfaces() {
        for surface in [
            rgb(107, 114, 128),
            rgb(123, 132, 148),
            rgb(127, 134, 255),
            rgb(0, 0, 220),
            rgb(245, 245, 245),
        ] {
            for preferred in [
                settings_switch_off_track(true, true),
                settings_switch_off_track(true, false),
                settings_switch_off_track(false, true),
                settings_switch_on_track(true, true),
                settings_switch_on_track(true, false),
                settings_switch_on_track(false, true),
                settings_switch_on_track(false, false),
            ] {
                let track = qualify_switch_track(preferred, surface, CONTRAST_NON_TEXT_MIN);
                assert!(contrast_ratio(track, surface) >= CONTRAST_NON_TEXT_MIN);
                assert!(contrast_ratio(text_on(track), track) >= CONTRAST_NON_TEXT_MIN);
            }
        }
    }

    fn switch_accents() -> [Hsla; 9] {
        [
            rgb(127, 134, 255),
            rgb(255, 212, 0),
            rgb(30, 58, 138),
            rgb(255, 20, 147),
            rgb(0, 255, 0),
            rgb(128, 128, 128),
            rgb(255, 255, 255),
            rgb(0, 0, 0),
            rgb(127, 134, 255).alpha(128.0 / 255.0),
        ]
    }

    #[test]
    fn accent_switch_matrix_preserves_contrast_hue_and_disabled_distinction() {
        for surface in [
            rgb(248, 249, 251),
            rgb(15, 15, 15),
            rgb(11, 11, 14),
            rgb(107, 114, 128),
            rgb(200, 210, 190),
        ] {
            for accent in switch_accents() {
                let enabled = qualify_accent_switch_track(accent, surface, CONTRAST_NON_TEXT_MIN);
                let disabled =
                    qualify_disabled_accent_switch_track(accent, surface, CONTRAST_NON_TEXT_MIN);
                let off = qualify_switch_track(
                    settings_switch_off_track(surface.l > 0.5, false),
                    surface,
                    CONTRAST_NON_TEXT_MIN,
                );
                for track in [enabled, disabled] {
                    assert_eq!(track.a, 1.0);
                    assert!(contrast_ratio(track, surface) >= CONTRAST_NON_TEXT_MIN);
                    assert!(contrast_ratio(text_on(track), track) >= CONTRAST_NON_TEXT_MIN);
                }
                let composite = opaque_composite(surface, accent);
                assert_eq!(enabled.h, composite.h);
                assert_eq!(enabled.s, composite.s);
                assert!(switch_colors_distinct(enabled, disabled));
                assert!(
                    switch_colors_distinct(disabled, off),
                    "surface={surface:?}, accent={accent:?}, disabled={disabled:?}, off={off:?}"
                );
            }
        }
    }

    #[test]
    fn accent_switch_changes_only_the_minimum_necessary_lightness() {
        for surface in [rgb(248, 249, 251), rgb(15, 15, 15), rgb(128, 128, 128)] {
            for accent in switch_accents() {
                let preferred = opaque_composite(surface, accent);
                let track =
                    minimal_switch_lightness(preferred, surface, CONTRAST_NON_TEXT_MIN).unwrap();
                if switch_track_meets_contrast(preferred, surface, CONTRAST_NON_TEXT_MIN) {
                    assert_eq!(track, preferred);
                } else {
                    let closer = Hsla {
                        l: track.l + (preferred.l - track.l).signum() * 0.00001,
                        ..track
                    };
                    assert!(!switch_track_meets_contrast(
                        closer,
                        surface,
                        CONTRAST_NON_TEXT_MIN
                    ));
                    for step in 0..=1000 {
                        let candidate = Hsla {
                            l: step as f32 / 1000.0,
                            ..preferred
                        };
                        if switch_track_meets_contrast(candidate, surface, CONTRAST_NON_TEXT_MIN) {
                            assert!(
                                (track.l - preferred.l).abs()
                                    <= (candidate.l - preferred.l).abs() + 0.000001
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn neutral_and_off_switch_tokens_remain_identical_for_every_accent() {
        use settings::SwitchOnStyle;
        for surface in [rgb(248, 249, 251), rgb(15, 15, 15), rgb(107, 114, 128)] {
            for accent in switch_accents() {
                for enabled in [true, false] {
                    for on in [true, false] {
                        let old = qualify_switch_track(
                            if on {
                                settings_switch_on_track(surface.l > 0.5, enabled)
                            } else {
                                settings_switch_off_track(surface.l > 0.5, enabled)
                            },
                            surface,
                            CONTRAST_NON_TEXT_MIN,
                        );
                        let neutral = resolve_switch_track(
                            SwitchOnStyle::Neutral,
                            on,
                            enabled,
                            surface,
                            accent,
                        );
                        assert_eq!(neutral, old);
                        assert_eq!(text_on(neutral), text_on(old));
                        if !on {
                            assert_eq!(
                                resolve_switch_track(
                                    SwitchOnStyle::Accent,
                                    false,
                                    enabled,
                                    surface,
                                    accent
                                ),
                                old
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn switch_argb_sample_keeps_alpha_until_it_is_composited() {
        let translucent = hex_to_hsla_argb("#807F86FF", 1.0).unwrap();
        let opaque = hex_to_hsla_argb("#7F86FF", 1.0).unwrap();
        assert_eq!(translucent.a, 128.0 / 255.0);
        for surface in [rgb(248, 249, 251), rgb(15, 15, 15)] {
            let track = qualify_accent_switch_track(translucent, surface, CONTRAST_NON_TEXT_MIN);
            assert_eq!(track.a, 1.0);
            assert_ne!(
                track,
                qualify_accent_switch_track(opaque, surface, CONTRAST_NON_TEXT_MIN)
            );
        }
    }

    #[test]
    fn random_accent_sweep_clears_contrast_after_eight_bit_conversion() {
        let mut seed = 0x82e7_405du32;
        for surface in [rgb(248, 249, 251), rgb(15, 15, 15)] {
            for _ in 0..4096 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let accent = rgb((seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8)
                    .alpha((seed & 255) as f32 / 255.0);
                for track in [
                    qualify_accent_switch_track(accent, surface, CONTRAST_NON_TEXT_MIN),
                    qualify_disabled_accent_switch_track(accent, surface, CONTRAST_NON_TEXT_MIN),
                ] {
                    for round in [true, false] {
                        let rounded_track = quantized_switch_color(track, round);
                        let rounded_surface = quantized_switch_color(surface, round);
                        let rounded_knob = quantized_switch_color(text_on(track), round);
                        assert!(
                            contrast_ratio(rounded_track, rounded_surface) >= CONTRAST_NON_TEXT_MIN
                        );
                        assert!(
                            contrast_ratio(rounded_knob, rounded_track) >= CONTRAST_NON_TEXT_MIN
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod user_color_tests {
    use super::*;
    use core::prelude::v1::test;

    /// The built-in Light, Dark and Midnight chat backgrounds (`bg_void`).
    fn chat_backgrounds() -> [Hsla; 3] {
        [
            LIGHT_SURFACES.void,
            DARK_SURFACES.void,
            MIDNIGHT_SURFACES.void,
        ]
    }

    fn rgb_hex(hex: u32) -> Hsla {
        Hsla::from(Rgba {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a: 1.0,
        })
    }

    fn to_hex(color: Hsla) -> u32 {
        let color = Rgba::from(color);
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
        (byte(color.r) << 16) | (byte(color.g) << 8) | byte(color.b)
    }

    /// (input, on the Light chat background, on the Dark chat background):
    /// Twitch's standard username palette, then white, black, yellow, cyan,
    /// navy, gray, pink, midnight blue and purple.
    const PINNED: [(u32, u32, u32); 24] = [
        (0xFF0000, 0xD50000, 0xFF0000),
        (0x0000FF, 0x0000FF, 0x6767FF),
        (0x00FF00, 0x007B00, 0x00FF00),
        (0xB22222, 0xB22222, 0xDB4444),
        (0xFF7F50, 0xC33400, 0xFF7F50),
        (0x9ACD32, 0x56721C, 0x9ACD32),
        (0xFF4500, 0xC33500, 0xFF4500),
        (0x2E8B57, 0x27774B, 0x2E8B57),
        (0xDAA520, 0x846413, 0xDAA520),
        (0xD2691E, 0xA55218, 0xD2691E),
        (0x5F9EA0, 0x447172, 0x5F9EA0),
        (0x1E90FF, 0x0067CC, 0x1E90FF),
        (0xFF69B4, 0xCE0067, 0xFF69B4),
        (0x8A2BE2, 0x8A2BE2, 0xA154E8),
        (0x00FF7F, 0x007A3D, 0x00FF7F),
        (0xFFFFFF, 0x696969, 0xFFFFFF),
        (0x000000, 0x000000, 0x7B7B7B),
        (0xFFFF00, 0x6D6D00, 0xFFFF00),
        (0x00FFFF, 0x007676, 0x00FFFF),
        (0x000080, 0x000080, 0x6767FF),
        (0x808080, 0x696969, 0x808080),
        (0xFFC0CB, 0xD40025, 0xFFC0CB),
        (0x191970, 0x191970, 0x6E6EDF),
        (0x800080, 0x800080, 0xD900D9),
    ];

    #[test]
    fn user_colors_on_default_chat_backgrounds_match_pinned_values() {
        let [light, dark, _] = chat_backgrounds();
        let (light, dark) = (user_color_reference(light), user_color_reference(dark));
        for (input, on_light, on_dark) in PINNED {
            let color = rgb_hex(input);
            assert_eq!(
                to_hex(readable_user_color(color, light)),
                on_light,
                "#{input:06X} on light"
            );
            assert_eq!(
                to_hex(readable_user_color(color, dark)),
                on_dark,
                "#{input:06X} on dark"
            );
        }
    }

    #[test]
    fn pale_names_clear_aa_on_light_chat_after_eight_bit_rounding() {
        let [light, dark, midnight] = chat_backgrounds();
        let light_rows = [
            light,
            opaque_composite(light, hsla(0.0, 0.0, 0.0, 0.04)),
            user_color_reference(light),
        ];
        // Light tan, bright cyan and light periwinkle.
        for input in [0xD2B48C, 0x00FFFF, 0xCCCCFF] {
            let color = rgb_hex(input);
            let out = readable_user_color(color, user_color_reference(light));
            let painted = rgb_hex(to_hex(out));
            assert!(
                contrast_ratio(painted, light) >= CONTRAST_TEXT_MIN,
                "#{input:06X}"
            );
            for row in light_rows {
                assert!(
                    contrast_ratio(out, row) >= CONTRAST_TEXT_MIN,
                    "#{input:06X} on {row:?}"
                );
            }
            for surface in [dark, midnight] {
                assert_eq!(user_color_reference(surface), surface);
            }
        }
    }

    #[test]
    fn names_lightened_on_a_saturated_chat_background_clear_aa_on_it() {
        // HSL lightness 0.63, but white reads better than black on it.
        let blue = rgb_hex(0x4040FF);
        assert_eq!(user_color_reference(blue), blue);
        let mut colors: Vec<Hsla> = PINNED.iter().map(|&(input, _, _)| rgb_hex(input)).collect();
        colors.extend([0xD2B48C, 0x00FFFF, 0xCCCCFF].map(rgb_hex));
        for color in colors {
            let out = readable_user_color(color, user_color_reference(blue));
            assert!(contrast_ratio(out, blue) >= CONTRAST_TEXT_MIN, "{color:?}");
        }
    }

    #[test]
    fn a_sample_name_is_readable_on_a_highlighted_row() {
        // The Light mention row, and strong fills either side of mid gray.
        for row in [
            rgb_hex(0x7F3F49).alpha(0.5),
            rgb_hex(0xFFD700).alpha(0.8),
            rgb_hex(0x1C7E8D),
        ] {
            let fill = opaque_composite(bg_void(), row);
            for name in [0x4F58F2, 0x187A3C, 0x2563EB].map(rgb_hex) {
                let contrast = contrast_ratio(username_on_row(name, row), fill);
                assert!(
                    contrast >= CONTRAST_TEXT_MIN,
                    "{name:?} on {row:?}: {contrast}"
                );
            }
        }
    }

    fn assert_readable(color: Hsla, surface: Hsla) {
        let out = readable_user_color(color, surface);
        let context = format!("color={color:?}, surface={surface:?}, out={out:?}");
        assert!(
            contrast_ratio(out, surface) >= CONTRAST_TEXT_MIN,
            "{context}"
        );
        assert_eq!(
            (out.h, out.s, out.a),
            (color.h, color.s, color.a),
            "{context}"
        );
        if contrast_ratio(color, surface) >= CONTRAST_TEXT_MIN {
            assert_eq!(out, color, "{context}");
            return;
        }
        if text_on_aa(surface).l == 0.0 {
            assert!(out.l < color.l, "{context}");
        } else {
            assert!(out.l > color.l, "{context}");
        }
        let step = (color.l - out.l).abs().min(0.001);
        let closer = Hsla {
            l: out.l + (color.l - out.l).signum() * step,
            ..out
        };
        assert!(
            contrast_ratio(closer, surface) < CONTRAST_TEXT_MIN,
            "{context}"
        );
    }

    #[test]
    fn normalized_user_colors_are_readable_and_keep_hue_saturation_and_alpha() {
        let mut surfaces = chat_backgrounds().to_vec();
        // Custom palettes: mid gray (where black and white both barely clear
        // 4.5:1), saturated yellow and blue (HSL lightness 0.5 either way),
        // and tinted dark and light surfaces.
        surfaces.extend([0x767676, 0xFFFF00, 0x0000FF, 0x1E1E2E, 0xFDF6E3].map(rgb_hex));

        let mut colors: Vec<Hsla> = PINNED.iter().map(|&(input, _, _)| rgb_hex(input)).collect();
        colors.extend(colors.clone().into_iter().map(|color| color.alpha(0.5)));
        let mut seed = 0x5eed_c010u32;
        for _ in 0..4096 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            colors.push(rgb_hex(seed >> 8).alpha((seed & 255) as f32 / 255.0));
        }

        for surface in surfaces {
            for &color in &colors {
                assert_readable(color, surface);
            }
        }
    }
}

#[cfg(test)]
mod control_contrast_tests {
    use super::*;
    use core::prelude::v1::test;

    fn rgb(r: u8, g: u8, b: u8) -> Hsla {
        Hsla::from(Rgba {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        })
    }

    /// The app surface of Light, Dark and Midnight, and whether it is light.
    fn theme_surfaces() -> [(Hsla, bool); 3] {
        [
            (LIGHT_SURFACES.surface, true),
            (DARK_SURFACES.surface, false),
            (MIDNIGHT_SURFACES.surface, false),
        ]
    }

    fn accents() -> [Hsla; 11] {
        [
            DEFAULT_ACCENT,
            rgb(130, 130, 130),
            rgb(127, 134, 255),
            rgb(255, 212, 0),
            rgb(30, 58, 138),
            rgb(255, 20, 147),
            rgb(0, 255, 0),
            rgb(128, 128, 128),
            rgb(255, 255, 255),
            rgb(0, 0, 0),
            rgb(127, 134, 255).alpha(128.0 / 255.0),
        ]
    }

    fn assert_states_readable(control: ControlColors, surface: Hsla, context: &str) {
        for state in [control.fill, control.hover_fill, control.pressed_fill] {
            let painted = opaque_composite(surface, state);
            let ratio = contrast_ratio(control.foreground, painted);
            assert!(
                ratio >= CONTRAST_TEXT_MIN,
                "{context}: {ratio} for {:?} on {painted:?}",
                control.foreground
            );
        }
    }

    #[test]
    fn filled_button_label_reads_on_rest_hover_and_pressed_for_every_theme_and_accent() {
        for (surface, light) in theme_surfaces() {
            let danger = filled_control(SIGNAL_RED.resolve_on(surface), light);
            assert_states_readable(danger, surface, "danger");
            for accent in accents() {
                let primary = filled_control(opaque_composite(surface, accent), light);
                assert_states_readable(primary, surface, &format!("primary {accent:?}"));
                for control in [primary, danger] {
                    assert_eq!(control.fill.a, 1.0);
                    assert_ne!(control.hover_fill, control.fill);
                    assert_ne!(control.pressed_fill, control.fill);
                    assert_ne!(control.pressed_fill, control.hover_fill);
                }
            }
        }
    }

    #[test]
    fn filled_button_hover_follows_the_theme_and_press_darkens() {
        let dark = filled_control(DEFAULT_ACCENT, false);
        assert_eq!(
            dark.hover_fill,
            lighten_hsla(DEFAULT_ACCENT, FILL_HOVER_STEP)
        );
        let light = filled_control(DEFAULT_ACCENT, true);
        assert!(relative_luminance(light.hover_fill) < relative_luminance(light.fill));
        for (surface, light) in theme_surfaces() {
            for rest in [DEFAULT_ACCENT, SIGNAL_RED.resolve_on(surface)] {
                let control = filled_control(rest, light);
                assert!(
                    relative_luminance(control.pressed_fill) < relative_luminance(control.fill),
                    "{rest:?}"
                );
            }
        }
    }

    #[test]
    fn chip_label_reads_on_every_tone_wash_for_every_theme() {
        for (surface, _) in theme_surfaces() {
            let mut tones = vec![
                (SIGNAL_RED.resolve_on(surface), "live"),
                (SIGNAL_GREEN.resolve_on(surface), "success"),
                (SIGNAL_YELLOW.resolve_on(surface), "warning"),
            ];
            tones.extend(accents().map(|accent| (accent, "accent")));
            let (secondary, elevated) = if surface == LIGHT_SURFACES.surface {
                (hsla(0.0, 0.0, 0.34, 1.0), LIGHT_SURFACES.elevated)
            } else if surface == DARK_SURFACES.surface {
                (hsla(0.0, 0.0, 0.75, 1.0), DARK_SURFACES.elevated)
            } else {
                (hsla(0.0, 0.0, 0.75, 1.0), MIDNIGHT_SURFACES.elevated)
            };
            let neutral = chip_foreground_on(surface, secondary, secondary, Some(elevated));
            assert!(contrast_ratio(neutral, elevated) >= CONTRAST_TEXT_MIN);
            for (ink, tone) in tones {
                let label = chip_foreground_on(surface, ink, ink, None);
                for alpha in CHIP_WASH_ALPHAS {
                    let painted = opaque_composite(surface, ink.opacity(alpha));
                    let ratio = contrast_ratio(label, painted);
                    assert!(
                        ratio >= CONTRAST_TEXT_MIN,
                        "{tone} {ink:?} at {alpha}: {ratio}"
                    );
                }
            }
        }
    }

    #[test]
    fn selected_button_foreground_reads_on_every_accent_wash() {
        for (surface, _) in theme_surfaces() {
            for accent in accents() {
                let control = selected_control_on(surface, accent, accent);
                assert_states_readable(control, surface, &format!("selected {accent:?}"));
                assert!(control.fill.a < control.hover_fill.a);
                assert!(control.hover_fill.a < control.pressed_fill.a);
            }
        }
    }

    #[test]
    fn disabled_button_foreground_stays_readable_on_every_theme() {
        let muted = [
            hsla(0.0, 0.0, 0.43, 1.0),
            DARK_TEXT_MUTED,
            hsla(0.0, 0.0, 0.52, 1.0),
        ];
        for ((surface, light), muted) in theme_surfaces().into_iter().zip(muted) {
            for filled in [true, false] {
                let control =
                    disabled_control_on(surface, light, filled, muted, gpui::transparent_black());
                let reads_on = if filled { control.fill } else { surface };
                assert!(contrast_ratio(control.foreground, reads_on) >= CONTRAST_TEXT_MIN);
                assert_eq!(control.fill, control.hover_fill);
                assert_eq!(control.fill, control.pressed_fill);
                if filled {
                    assert_ne!(control.fill, surface);
                }
            }
        }
    }
}

/// Held by a test that edits the live accent or highlight colors, and by any
/// test that compares two reads of them, so the edits cannot land in between.
#[cfg(test)]
pub(crate) fn live_color_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod palette_tests {
    use super::*;
    use core::prelude::v1::test;

    fn stack(surfaces: &SurfaceStack) -> [Hsla; 4] {
        [
            surfaces.void,
            surfaces.plate,
            surfaces.surface,
            surfaces.elevated,
        ]
    }

    #[test]
    fn dark_surfaces_are_ordered_and_a_visible_step_above_midnight() {
        let dark = stack(&DARK_SURFACES);
        let midnight = stack(&MIDNIGHT_SURFACES);
        for pair in dark.windows(2) {
            assert!(pair[0].l < pair[1].l, "{pair:?}");
            assert!(relative_luminance(pair[0]) < relative_luminance(pair[1]));
        }
        for (dark, midnight) in dark.into_iter().zip(midnight) {
            assert!(dark.l - midnight.l >= 0.04, "{dark:?} vs {midnight:?}");
            assert!(relative_luminance(dark) > relative_luminance(midnight));
        }
        assert!(DARK_HOVER.l > DARK_SURFACES.elevated.l);
    }

    #[test]
    fn theme_previews_follow_the_live_constants_and_tell_dark_from_midnight() {
        let dark = theme_preview_surfaces(ThemeMode::Dark);
        let midnight = theme_preview_surfaces(ThemeMode::Midnight);
        let light = theme_preview_surfaces(ThemeMode::Light);
        assert_ne!(dark.background, midnight.background);
        assert!(dark.background.l - midnight.background.l >= 0.04);
        assert_ne!(dark.sidebar, midnight.sidebar);
        assert_eq!(dark.background, DARK_SURFACES.void);
        assert_eq!(midnight.sidebar, MIDNIGHT_SURFACES.plate);
        assert_eq!(light.border, LIGHT_BORDER);
        for preview in [dark, midnight, light] {
            for color in [
                preview.background,
                preview.sidebar,
                preview.border,
                preview.text,
            ] {
                assert_eq!(color.a, 1.0);
            }
            assert!(contrast_ratio(preview.text, preview.background) >= CONTRAST_TEXT_MIN);
        }
    }

    #[test]
    fn dark_chrome_still_reads_on_every_dark_surface() {
        let mut surfaces = stack(&DARK_SURFACES).to_vec();
        surfaces.push(DARK_HOVER);
        for surface in surfaces {
            assert!(
                contrast_ratio(DARK_TEXT_MUTED, surface) >= CONTRAST_TEXT_MIN,
                "{surface:?}"
            );
            assert!(
                contrast_ratio(TEXT_TERTIARY.dark, surface) >= CONTRAST_TEXT_MIN,
                "{surface:?}"
            );
        }
        let mut ruled = stack(&DARK_SURFACES).to_vec();
        ruled.push(DARK_HOVER);
        for surface in ruled {
            assert!(
                contrast_ratio(DARK_BORDER, surface) >= CONTRAST_RULE_MIN,
                "{surface:?}"
            );
            assert!(
                contrast_ratio(DARK_BORDER_SUBTLE, surface) >= CONTRAST_SUBTLE_RULE_MIN,
                "{surface:?}"
            );
        }
        for surface in stack(&DARK_SURFACES) {
            let hovered = opaque_composite(surface, hsla(0.0, 0.0, 1.0, 0.06));
            assert!(contrast_ratio(hovered, surface) >= 1.1, "{surface:?}");
        }
    }

    #[test]
    fn generated_palettes_keep_the_built_in_contrast_floors() {
        for is_light in [false, true] {
            for saturation in [0.0, 0.15, 1.0] {
                for step in 0..12 {
                    let palette = settings::CustomTheme {
                        base_color: settings::hsl_to_hex(step as f32 / 12.0, 0.8, 0.6),
                        is_light,
                        saturation,
                    }
                    .generate_palette();
                    let color = |hex: &str| hex_to_hsla(hex).expect("generated hex should parse");
                    let hover = color(&palette.bg_hover);
                    let subtle = generated_border_subtle(hover);
                    let context = format!("light={is_light} sat={saturation} hue={step}");
                    for surface in [
                        color(&palette.bg_void),
                        color(&palette.bg_plate),
                        color(&palette.bg_surface),
                        color(&palette.bg_elevated),
                        hover,
                    ] {
                        let muted = contrast_ratio(color(&palette.text_muted), surface);
                        assert!(muted >= CONTRAST_TEXT_MIN, "{context} muted {muted}");
                        let secondary = contrast_ratio(color(&palette.text_secondary), surface);
                        assert!(
                            secondary >= muted,
                            "{context} secondary {secondary} {muted}"
                        );
                        let border = contrast_ratio(color(&palette.border), surface);
                        assert!(border >= CONTRAST_RULE_MIN, "{context} border {border}");
                        let subtle = contrast_ratio(subtle, surface);
                        assert!(
                            (CONTRAST_SUBTLE_RULE_MIN..border).contains(&subtle),
                            "{context} subtle {subtle} border {border}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn accent_text_reads_on_dark_themes_and_leaves_the_default_accent_alone() {
        let default = hex_to_hsla(settings::DEFAULT_ACCENT_COLOR).expect("default accent");
        for hover in [DARK_HOVER, MIDNIGHT_HOVER] {
            assert_eq!(accent_text_on(default, hover), default);
            assert_eq!(accent_text_on(DEFAULT_ACCENT, hover), DEFAULT_ACCENT);
            // The quick accents, then a navy and near-black blues only a custom
            // accent can be.
            for hex in [
                "#ff0066", "#9146ff", "#3b82f6", "#10b981", "#f59e0b", "#06b6d4", "#ec4899",
                "#1e3a8a", "#000033", "#00001a",
            ] {
                let accent = hex_to_hsla(hex).expect("accent preset");
                let text = accent_text_on(accent, hover);
                let ratio = contrast_ratio(text, hover);
                assert!(ratio >= CONTRAST_TEXT_MIN, "{hex} on {hover:?} is {ratio}");
                assert_eq!(
                    (text.h, text.s),
                    (accent.h, accent.s),
                    "{hex} keeps its hue"
                );
            }
        }
    }

    #[test]
    fn fixed_semantic_colors_read_on_their_surface_family() {
        let light_surfaces = [
            LIGHT_SURFACES.void,
            LIGHT_SURFACES.plate,
            LIGHT_SURFACES.surface,
            // A light custom palette's typical cream surface.
            hsla(44.0 / 360.0, 0.87, 0.94, 1.0),
        ];
        let mut dark_surfaces = stack(&DARK_SURFACES).to_vec();
        dark_surfaces.extend(stack(&MIDNIGHT_SURFACES));
        for (pair, minimum) in [
            (&TEXT_TERTIARY, CONTRAST_TEXT_MIN),
            (&LINK, CONTRAST_TEXT_MIN),
            (&OPENED_LINK, CONTRAST_TEXT_MIN),
            (&SIGNAL_GREEN, CONTRAST_NON_TEXT_MIN),
            (&SIGNAL_RED, CONTRAST_NON_TEXT_MIN),
            (&SIGNAL_YELLOW, CONTRAST_NON_TEXT_MIN),
        ] {
            for surface in light_surfaces {
                assert_eq!(pair.resolve_on(surface), pair.light);
                assert!(
                    contrast_ratio(pair.light, surface) >= minimum,
                    "{:?} on {surface:?}",
                    pair.light
                );
                // The dark variant is what a light custom palette used to get.
                assert!(contrast_ratio(pair.light, surface) > contrast_ratio(pair.dark, surface));
            }
            // Saturated blue: HSL lightness 0.63 but a dark background.
            assert_eq!(
                pair.resolve_on(hsla(240.0 / 360.0, 1.0, 0.63, 1.0)),
                pair.dark
            );
            for &surface in &dark_surfaces {
                assert_eq!(pair.resolve_on(surface), pair.dark);
                assert!(
                    contrast_ratio(pair.dark, surface) >= minimum,
                    "{:?} on {surface:?}",
                    pair.dark
                );
            }
        }
    }

    #[test]
    fn accent_and_highlight_edits_are_visible_on_the_next_read() {
        /// Puts the live accent and mention color back even if the test
        /// panics, so tests running in parallel never see the test values.
        struct Restore {
            accent: String,
            mention: String,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                settings::set_primary_accent_color(std::mem::take(&mut self.accent));
                settings::set_highlight_color(
                    HighlightColorKind::Mention,
                    std::mem::take(&mut self.mention),
                );
            }
        }
        let _live_colors = live_color_test_lock();
        let restore = Restore {
            accent: settings::get_primary_accent_color(),
            mention: settings::get_highlight_color(HighlightColorKind::Mention),
        };
        let highlight_version = highlight_render_key();

        settings::set_primary_accent_color("#123456".to_string());
        settings::set_highlight_color(HighlightColorKind::Mention, "#80A1B2C3".to_string());
        let first_accent = accent();
        let accent_text_ratio = contrast_ratio(accent_text(), bg_hover());
        let first_mention = (mention_bg(), mention_border());

        settings::set_primary_accent_color("#654321".to_string());
        settings::set_highlight_color(HighlightColorKind::Mention, "#C3B2A1".to_string());
        let second_accent = accent();
        let second_mention = (mention_bg(), mention_border());

        drop(restore);

        assert!(
            accent_text_ratio >= CONTRAST_TEXT_MIN,
            "a navy accent's text is {accent_text_ratio}"
        );
        assert!(highlight_render_key() > highlight_version);
        if current_theme() != ThemeMode::ThemeFile {
            assert_eq!(first_accent, hex_to_hsla("#123456").unwrap());
            assert_eq!(second_accent, hex_to_hsla("#654321").unwrap());
        }
        assert_eq!(first_mention.0, hex_to_hsla_argb("#80A1B2C3", 0.0).unwrap());
        assert_eq!(first_mention.1, hex_to_hsla("#A1B2C3").unwrap());
        assert_eq!(
            second_mention.0,
            hex_to_hsla_argb("#C3B2A1", highlight_alpha::MENTION).unwrap()
        );
        assert_eq!(second_mention.1, hex_to_hsla("#C3B2A1").unwrap());
    }
}

/// Create an HSLA color from components
/// h: 0.0-1.0 (hue)
/// s: 0.0-1.0 (saturation)
/// l: 0.0-1.0 (lightness)
/// a: 0.0-1.0 (alpha)
const fn hsla(h: f32, s: f32, l: f32, a: f32) -> Hsla {
    Hsla { h, s, l, a }
}
