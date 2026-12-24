//! Chat emote settings.

use crate::backend::{
    self,
    settings::{
        self, EmojiStyle, EmoteDisplayFlag, EmoteDisplayRule, EmoteRuleScope, TwitchBadgeGroup,
    },
};
use crate::components::settings::settings_navigation::SettingDescriptor;
use crate::components::settings::widgets::{
    SelectOption, SettingsPageUi, action_button_keyed, empty_state, labelled_toggle, setting_reset,
    setting_row, setting_target, settings_defaults, settings_disclosure_with_layout,
    settings_group_contents, settings_keyboard_control, settings_select, settings_subheading,
    settings_summary_disclosure,
};
use crate::components::ui::ButtonExt;
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

const EMOTES_DISCLOSURE: &str = "chat-more-emotes";
const EMOTE_RULES_DISCLOSURE: &str = "chat-emote-display-rules";

const EMOJI_STYLE: SettingDescriptor = SettingDescriptor {
    id: "emotes.emoji-style",
    label: "Emoji style",
    aliases: &[
        "twemoji",
        "noto",
        "native emoji",
        "emoji font",
        "Emoji Style",
    ],
    control_id: "emoji-style",
    disclosures: &[EMOTES_DISCLOSURE],
};
const EMOTE_SPACING: SettingDescriptor = SettingDescriptor {
    id: "emotes.spacing",
    label: "No spacing between adjacent emotes",
    aliases: &["emote spacing", "gap", "padding"],
    control_id: "emote-spacing",
    disclosures: &[EMOTES_DISCLOSURE],
};
const ZERO_WIDTH_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.zero-width",
    label: "Enable zero-width emotes",
    aliases: &["overlay emote", "zero width", "stacked"],
    control_id: "zero-width",
    disclosures: &[EMOTES_DISCLOSURE],
};
const GIANT_EMOTE_SCALE: SettingDescriptor = SettingDescriptor {
    id: "emotes.giant-emote-scale",
    label: "Giant emote size",
    aliases: &["gigantify", "gigantified", "ffz:ge", "giant emote"],
    control_id: "giant-emote-scale",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_GIF_SCALE: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-gif-scale",
    label: "Twitch GIF size",
    aliases: &["gif", "giphy", "twitch gif", "gif scale"],
    control_id: "twitch-gif-scale",
    disclosures: &[EMOTES_DISCLOSURE],
};
const EMOTE_MODIFIERS: SettingDescriptor = SettingDescriptor {
    id: "emotes.modifiers",
    label: "FFZ & BTTV emote modifiers",
    aliases: &[
        "modifier",
        "modifiers",
        "ffzX",
        "ffzY",
        "ffzW",
        "ffzSpin",
        "ffzRainbow",
        "ffzCursed",
        "bttv modifier",
    ],
    control_id: "emote-modifiers",
    disclosures: &[EMOTES_DISCLOSURE],
};
const ANIMATE_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.animate",
    label: "Animate emotes",
    aliases: &["animated emotes", "gif", "playback"],
    control_id: "animate-emotes",
    disclosures: &[],
};
const ANIMATE_ONLY_WHEN_FOCUSED: SettingDescriptor = SettingDescriptor {
    id: "emotes.animate-only-when-focused",
    label: "Animate only while Echo is focused",
    aliases: &["pause emotes", "unfocused", "background", "battery", "gif"],
    control_id: "animate-only-when-focused",
    disclosures: &[EMOTES_DISCLOSURE],
};
const SEVENTV_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.seventv",
    label: "7TV emotes",
    aliases: &["7tv", "seventv", "provider"],
    control_id: "7tv-emotes",
    disclosures: &[EMOTES_DISCLOSURE],
};
const BTTV_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.bttv",
    label: "BetterTTV emotes",
    aliases: &["bttv", "betterttv", "provider"],
    control_id: "bttv-emotes",
    disclosures: &[EMOTES_DISCLOSURE],
};
const FFZ_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.ffz",
    label: "FrankerFaceZ emotes",
    aliases: &["ffz", "frankerfacez", "provider"],
    control_id: "ffz-emotes",
    disclosures: &[EMOTES_DISCLOSURE],
};
const ACCOUNT_EMOTES: SettingDescriptor = SettingDescriptor {
    id: "emotes.account",
    label: "Twitch subscriptions and personal 7TV",
    aliases: &["account emotes", "subscription", "refresh", "personal"],
    control_id: "account-emotes-refresh",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_AUTHORITY_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-authority-badges",
    label: "Twitch staff badges",
    aliases: &[
        "staff",
        "admin",
        "global moderator",
        "authority",
        "hide badges",
    ],
    control_id: "twitch-authority-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_CHANNEL_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-channel-badges",
    label: "Channel role badges",
    aliases: &[
        "broadcaster",
        "moderator",
        "vip",
        "channel badge",
        "hide badges",
    ],
    control_id: "twitch-channel-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_SUBSCRIBER_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-subscriber-badges",
    label: "Subscriber badges",
    aliases: &["subscriber", "founder", "sub badge", "hide badges"],
    control_id: "twitch-subscriber-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_PREDICTION_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-prediction-badges",
    label: "Prediction badges",
    aliases: &["prediction", "hide badges"],
    control_id: "twitch-prediction-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const TWITCH_VANITY_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.twitch-vanity-badges",
    label: "Other Twitch badges",
    aliases: &[
        "vanity",
        "prime",
        "turbo",
        "bits",
        "sub gifter",
        "hide badges",
    ],
    control_id: "twitch-vanity-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const FFZ_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.ffz-badges",
    label: "FrankerFaceZ badges",
    aliases: &["ffz", "third party badge"],
    control_id: "ffz-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const BTTV_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.bttv-badges",
    label: "BetterTTV badges",
    aliases: &["bttv", "third party badge"],
    control_id: "bttv-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const BTTV_PRO_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.bttv-pro-badges",
    label: "BetterTTV Pro badges",
    aliases: &["bttv pro", "third party badge"],
    control_id: "bttv-pro-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const FFZ_BOT_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.ffz-bot-badges",
    label: "FrankerFaceZ bot badges",
    aliases: &["ffz bot", "third party badge"],
    control_id: "ffz-bot-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const DANKCHAT_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.dankchat-badges",
    label: "DankChat badges",
    aliases: &["dankchat", "third party badge"],
    control_id: "dankchat-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const FFZAP_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.ffzap-badges",
    label: "FFZ:AP badges",
    aliases: &["ffzap", "ffz:ap", "third party badge"],
    control_id: "ffzap-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const CHATSEN_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.chatsen-badges",
    label: "Chatsen badges",
    aliases: &["chatsen", "third party badge"],
    control_id: "chatsen-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const BLUZYRINO_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.bluzyrino-badges",
    label: "Bluzyrino badges",
    aliases: &["bluzyrino", "third party badge"],
    control_id: "bluzyrino-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const LIMERINO_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.limerino-badges",
    label: "Limerino badges",
    aliases: &["limerino", "third party badge"],
    control_id: "limerino-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const JILCHAT_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.jilchat-badges",
    label: "JilChat badges",
    aliases: &["jilchat", "third party badge"],
    control_id: "jilchat-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const BADGEHQ_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.badgehq-badges",
    label: "BadgeHQ badges",
    aliases: &["badgehq", "third party badge"],
    control_id: "badgehq-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const SEVENTV_NAME_PAINTS: SettingDescriptor = SettingDescriptor {
    id: "emotes.seventv-name-paints",
    label: "7TV name paints",
    aliases: &["paint", "gradient", "cosmetic", "username color"],
    control_id: "7tv-name-paints",
    disclosures: &[EMOTES_DISCLOSURE],
};
const SEVENTV_COSMETIC_BADGES: SettingDescriptor = SettingDescriptor {
    id: "emotes.seventv-cosmetic-badges",
    label: "Cosmetic badges",
    aliases: &["7tv", "cosmetic", "badge"],
    control_id: "7tv-cosmetic-badges",
    disclosures: &[EMOTES_DISCLOSURE],
};
const SEVENTV_PROFILE_AVATARS: SettingDescriptor = SettingDescriptor {
    id: "emotes.seventv-profile-avatars",
    label: "Profile avatars",
    aliases: &["7tv", "avatar", "user card"],
    control_id: "7tv-profile-avatars",
    disclosures: &[EMOTES_DISCLOSURE],
};

const EMOTE_DISPLAY_RULES: SettingDescriptor = SettingDescriptor {
    id: "emotes.display-rules",
    label: "Emote display rules",
    aliases: &[
        "show emote as text",
        "emote as text",
        "still image",
        "stop emote animation",
        "freeze animated emote",
        "ignore emote",
        "photosensitive",
    ],
    control_id: "emote-display-rules",
    disclosures: &[EMOTE_RULES_DISCLOSURE],
};

/// Twitch's own badge groups in display order, with the row that hides each.
const TWITCH_BADGE_TOGGLES: [(SettingDescriptor, TwitchBadgeGroup, &str); 5] = [
    (
        TWITCH_AUTHORITY_BADGES,
        TwitchBadgeGroup::Authority,
        "Show Twitch staff, admin and global moderator badges in chat",
    ),
    (
        TWITCH_CHANNEL_BADGES,
        TwitchBadgeGroup::Channel,
        "Show broadcaster, moderator and VIP badges in chat",
    ),
    (
        TWITCH_SUBSCRIBER_BADGES,
        TwitchBadgeGroup::Subscriber,
        "Show subscriber and founder badges in chat",
    ),
    (
        TWITCH_PREDICTION_BADGES,
        TwitchBadgeGroup::Predictions,
        "Show which outcome a chatter picked in a prediction",
    ),
    (
        TWITCH_VANITY_BADGES,
        TwitchBadgeGroup::Vanity,
        "Show Prime, Turbo, bits, sub gifter and event badges in chat",
    ),
];

pub const CHAT_EMOTES_PRIMARY_SETTINGS: &[SettingDescriptor] = &[ANIMATE_EMOTES];
pub const CHAT_EMOTE_RULES_SETTINGS: &[SettingDescriptor] = &[EMOTE_DISPLAY_RULES];
pub const CHAT_EMOTES_MORE_SETTINGS: &[SettingDescriptor] = &[
    ANIMATE_ONLY_WHEN_FOCUSED,
    EMOJI_STYLE,
    EMOTE_SPACING,
    ZERO_WIDTH_EMOTES,
    GIANT_EMOTE_SCALE,
    TWITCH_GIF_SCALE,
    EMOTE_MODIFIERS,
    SEVENTV_EMOTES,
    BTTV_EMOTES,
    FFZ_EMOTES,
    ACCOUNT_EMOTES,
    TWITCH_AUTHORITY_BADGES,
    TWITCH_CHANNEL_BADGES,
    TWITCH_SUBSCRIBER_BADGES,
    TWITCH_PREDICTION_BADGES,
    TWITCH_VANITY_BADGES,
    FFZ_BADGES,
    BTTV_BADGES,
    BTTV_PRO_BADGES,
    FFZ_BOT_BADGES,
    DANKCHAT_BADGES,
    FFZAP_BADGES,
    CHATSEN_BADGES,
    BLUZYRINO_BADGES,
    LIMERINO_BADGES,
    JILCHAT_BADGES,
    BADGEHQ_BADGES,
    SEVENTV_NAME_PAINTS,
    SEVENTV_COSMETIC_BADGES,
    SEVENTV_PROFILE_AVATARS,
];

// Legacy anchor tables retain their original membership while routing to Chat.
pub const EMOTES_DISPLAY_SETTINGS: &[SettingDescriptor] = &[
    EMOJI_STYLE,
    EMOTE_SPACING,
    ZERO_WIDTH_EMOTES,
    GIANT_EMOTE_SCALE,
    TWITCH_GIF_SCALE,
    EMOTE_MODIFIERS,
    ANIMATE_EMOTES,
    ANIMATE_ONLY_WHEN_FOCUSED,
];
pub const EMOTES_PROVIDERS_SETTINGS: &[SettingDescriptor] =
    &[SEVENTV_EMOTES, BTTV_EMOTES, FFZ_EMOTES, ACCOUNT_EMOTES];
pub const EMOTES_COSMETICS_SETTINGS: &[SettingDescriptor] = &[
    TWITCH_AUTHORITY_BADGES,
    TWITCH_CHANNEL_BADGES,
    TWITCH_SUBSCRIBER_BADGES,
    TWITCH_PREDICTION_BADGES,
    TWITCH_VANITY_BADGES,
    FFZ_BADGES,
    BTTV_BADGES,
    BTTV_PRO_BADGES,
    FFZ_BOT_BADGES,
    DANKCHAT_BADGES,
    FFZAP_BADGES,
    CHATSEN_BADGES,
    BLUZYRINO_BADGES,
    LIMERINO_BADGES,
    JILCHAT_BADGES,
    BADGEHQ_BADGES,
    SEVENTV_NAME_PAINTS,
    SEVENTV_COSMETIC_BADGES,
    SEVENTV_PROFILE_AVATARS,
];

#[derive(Clone)]
struct EmoteSettings {
    remove_spacing: bool,
    emoji_style: EmojiStyle,
    zero_width_enabled: bool,
    enable_seventv_emotes: bool,
    enable_bttv_emotes: bool,
    enable_ffz_emotes: bool,
    show_ffz_badges: bool,
    show_bttv_badges: bool,
    show_bttv_pro_badges: bool,
    show_ffz_bot_badges: bool,
    show_seventv_name_paints: bool,
    show_seventv_paint_shadows: bool,
    show_seventv_cosmetic_badges: bool,
    show_seventv_profile_avatars: bool,
}

fn current() -> EmoteSettings {
    EmoteSettings {
        remove_spacing: settings::get_remove_emote_spacing(),
        emoji_style: settings::get_emoji_style(),
        zero_width_enabled: settings::get_zero_width_enabled(),
        enable_seventv_emotes: settings::get_enable_seventv_emotes(),
        enable_bttv_emotes: settings::get_enable_bttv_emotes(),
        enable_ffz_emotes: settings::get_enable_ffz_emotes(),
        show_ffz_badges: settings::get_show_ffz_badges(),
        show_bttv_badges: settings::get_show_bttv_badges(),
        show_bttv_pro_badges: settings::get_show_bttv_pro_badges(),
        show_ffz_bot_badges: settings::get_show_ffz_bot_badges(),
        show_seventv_name_paints: settings::get_show_seventv_name_paints(),
        show_seventv_paint_shadows: settings::get_show_seventv_paint_shadows(),
        show_seventv_cosmetic_badges: settings::get_show_seventv_cosmetic_badges(),
        show_seventv_profile_avatars: settings::get_show_seventv_profile_avatars(),
    }
}

/// The one emote preference shown with Chat's primary rows.
pub fn render_chat_emotes_primary<T: 'static>(
    ui: &mut SettingsPageUi,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let value = settings::get_animate_emotes();
    let default = settings_defaults().animate_emotes;
    let modified = value != default;
    setting_target(
        ANIMATE_EMOTES,
        crate::components::settings::widgets::setting_compact_row(
            ANIMATE_EMOTES.id,
            ANIMATE_EMOTES.label,
            Some("Play animated emotes in chat, tooltips, and previews"),
            labelled_toggle(
                SharedString::from(format!("toggle-{}", ANIMATE_EMOTES.control_id)),
                ANIMATE_EMOTES.label,
                value,
                cx,
                |enabled, cx| {
                    settings::set_animate_emotes(enabled);
                    cx.notify();
                },
            ),
            modified,
            modified.then(|| {
                setting_reset(
                    "reset-animate-emotes",
                    ANIMATE_EMOTES.label,
                    cx,
                    move |cx| {
                        settings::set_animate_emotes(default);
                        cx.notify();
                    },
                )
            }),
            ui.stacked,
        ),
    )
}

/// The contextual emote controls, owned by the enclosing Emotes surface.
pub fn render_chat_emotes_more<T: 'static>(
    ui: &mut SettingsPageUi,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let current = current();
    let defaults = settings_defaults();
    let emotes = ui.disclosure(EMOTES_DISCLOSURE, cx);
    let emoji_select = ui.select(EMOJI_STYLE.control_id, cx);
    let giant_scale_select = ui.select(GIANT_EMOTE_SCALE.control_id, cx);
    let gif_scale_select = ui.select(TWITCH_GIF_SCALE.control_id, cx);
    let giant_emote_scale = settings::get_giant_emote_scale();
    let twitch_gif_scale = settings::get_twitch_gif_scale();
    let hidden_paints = settings::get_hidden_seventv_paints();
    let giant_scale_modified = (giant_emote_scale - defaults.giant_emote_scale).abs() > 0.01;
    let gif_scale_modified = (twitch_gif_scale - defaults.twitch_gif_scale).abs() > 0.01;
    let stacked = ui.stacked;
    let modified_count = usize::from(current.emoji_style != defaults.emoji_style)
        + usize::from(current.remove_spacing != defaults.remove_emote_spacing)
        + usize::from(current.zero_width_enabled != defaults.zero_width_enabled)
        + usize::from(giant_scale_modified)
        + usize::from(gif_scale_modified)
        + usize::from(!hidden_paints.is_empty())
        + usize::from(current.enable_seventv_emotes != defaults.enable_seventv_emotes)
        + usize::from(current.enable_bttv_emotes != defaults.enable_bttv_emotes)
        + usize::from(current.enable_ffz_emotes != defaults.enable_ffz_emotes)
        + usize::from(current.show_ffz_badges != defaults.show_ffz_badges)
        + usize::from(current.show_bttv_badges != defaults.show_bttv_badges)
        + usize::from(current.show_bttv_pro_badges != defaults.show_bttv_pro_badges)
        + usize::from(current.show_ffz_bot_badges != defaults.show_ffz_bot_badges);
    let paints_modified = current.show_seventv_name_paints != defaults.show_seventv_name_paints
        || current.show_seventv_paint_shadows != defaults.show_seventv_paint_shadows;
    let animate_only_when_focused = settings::get_animate_only_when_focused();
    let modified_count = modified_count
        + usize::from(animate_only_when_focused != defaults.animate_only_when_focused)
        + usize::from(paints_modified)
        + TWITCH_BADGE_TOGGLES
            .iter()
            .filter(|(_, group, _)| {
                settings::get_show_twitch_badge_group(*group)
                    != defaults.shows_twitch_badge_group(*group)
            })
            .count()
        + usize::from(
            current.show_seventv_cosmetic_badges != defaults.show_seventv_cosmetic_badges,
        )
        + usize::from(
            current.show_seventv_profile_avatars != defaults.show_seventv_profile_avatars,
        );

    settings_disclosure_with_layout(
        EMOTES_DISCLOSURE,
        "Emotes, providers and badges",
        Some("Emoji, spacing, providers, badges, and cosmetics"),
        modified_count,
        &emotes,
        stacked,
        cx,
        move |cx| {
            let emoji_modified = current.emoji_style != defaults.emoji_style;
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(Spacing::MD))
                .child(settings_subheading("Emotes"))
                .child(crate::components::settings::widgets::setting_toggle_row(
                    ANIMATE_ONLY_WHEN_FOCUSED,
                    animate_only_when_focused,
                    defaults.animate_only_when_focused,
                    "Hold animated emotes on their current frame while another app has focus and the \
                     stream overlay is closed",
                    stacked,
                    cx,
                    settings::set_animate_only_when_focused,
                ))
                .child(setting_target(
                    EMOJI_STYLE,
                    setting_row(
                        EMOJI_STYLE.id,
                        EMOJI_STYLE.label,
                        Some("Choose how standard emoji render"),
                        settings_select(
                            EMOJI_STYLE.control_id,
                            EMOJI_STYLE.label,
                            &[
                                SelectOption::new("Twemoji", "Twemoji"),
                                SelectOption::new("Noto", "Noto"),
                                SelectOption::new("Native", "Native"),
                            ],
                            emoji_style_name(current.emoji_style),
                            &emoji_select,
                            cx,
                            |value, cx| {
                                settings::set_emoji_style(emoji_style_from_name(&value));
                                cx.notify();
                            },
                        ),
                        emoji_modified,
                        emoji_modified.then(|| {
                            setting_reset("reset-emoji-style", EMOJI_STYLE.label, cx, move |cx| {
                                settings::set_emoji_style(defaults.emoji_style);
                                cx.notify();
                            })
                        }),
                        stacked,
                    ),
                ))
                .child(crate::components::settings::widgets::setting_toggle_row(
                    EMOTE_SPACING,
                    current.remove_spacing,
                    defaults.remove_emote_spacing,
                    "Remove gaps between consecutive emotes while keeping text spacing",
                    stacked,
                    cx,
                    settings::set_remove_emote_spacing,
                ))
                .child(crate::components::settings::widgets::setting_toggle_row(
                    ZERO_WIDTH_EMOTES,
                    current.zero_width_enabled,
                    defaults.zero_width_enabled,
                    "Allow emotes that overlay other emotes",
                    stacked,
                    cx,
                    settings::set_zero_width_enabled,
                ))
                .child(setting_target(
                    GIANT_EMOTE_SCALE,
                    setting_row(
                        GIANT_EMOTE_SCALE.id,
                        GIANT_EMOTE_SCALE.label,
                        Some("Size multiplier for Twitch gigantified and FFZ:GE giant emotes"),
                        settings_select(
                            GIANT_EMOTE_SCALE.control_id,
                            GIANT_EMOTE_SCALE.label,
                            &[
                                SelectOption::new("1.5", "1.5x"),
                                SelectOption::new("2.0", "2.0x"),
                                SelectOption::new("2.5", "2.5x"),
                                SelectOption::new("3.0", "3.0x"),
                                SelectOption::new("4.0", "4.0x"),
                            ],
                            &format!("{giant_emote_scale:.1}"),
                            &giant_scale_select,
                            cx,
                            |value, cx| {
                                if let Ok(parsed) = value.parse::<f32>() {
                                    settings::set_giant_emote_scale(parsed);
                                    cx.notify();
                                }
                            },
                        ),
                        giant_scale_modified,
                        giant_scale_modified.then(|| {
                            setting_reset(
                                "reset-giant-emote-scale",
                                GIANT_EMOTE_SCALE.label,
                                cx,
                                move |cx| {
                                    settings::set_giant_emote_scale(defaults.giant_emote_scale);
                                    cx.notify();
                                },
                            )
                        }),
                        stacked,
                    ),
                ))
                .child(setting_target(
                    TWITCH_GIF_SCALE,
                    setting_row(
                        TWITCH_GIF_SCALE.id,
                        TWITCH_GIF_SCALE.label,
                        Some("Size multiplier for inline Twitch GIFs in chat"),
                        settings_select(
                            TWITCH_GIF_SCALE.control_id,
                            TWITCH_GIF_SCALE.label,
                            &[
                                SelectOption::new("0.5", "50%"),
                                SelectOption::new("0.75", "75%"),
                                SelectOption::new("1.0", "100%"),
                                SelectOption::new("1.25", "125%"),
                                SelectOption::new("1.5", "150%"),
                                SelectOption::new("2.0", "200%"),
                            ],
                            &format!("{twitch_gif_scale}"),
                            &gif_scale_select,
                            cx,
                            |value, cx| {
                                if let Ok(parsed) = value.parse::<f32>() {
                                    settings::set_twitch_gif_scale(parsed);
                                    cx.notify();
                                }
                            },
                        ),
                        gif_scale_modified,
                        gif_scale_modified.then(|| {
                            setting_reset(
                                "reset-twitch-gif-scale",
                                TWITCH_GIF_SCALE.label,
                                cx,
                                move |cx| {
                                    settings::set_twitch_gif_scale(defaults.twitch_gif_scale);
                                    cx.notify();
                                },
                            )
                        }),
                        stacked,
                    ),
                ))
                .child(crate::components::settings::widgets::setting_toggle_row(
                    EMOTE_MODIFIERS,
                    settings::get_enable_emote_modifiers(),
                    true,
                    "Apply FrankerFaceZ and BetterTTV emote modifiers (flip, wide, spin, rainbow, cursed, shake, etc.)",
                    stacked,
                    cx,
                    settings::set_enable_emote_modifiers,
                ))
                .when(settings::get_enable_emote_modifiers(), |el| {
                    let disabled = settings::get_disabled_emote_modifiers();
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1p5()
                            .pt_1()
                            .children(
                                echo_emote_core::emote_modifiers::MODIFIER_TOGGLES
                                    .iter()
                                    .enumerate()
                                    .map(|(idx, &(_, key, label))| {
                                        let is_enabled = !disabled
                                            .iter()
                                            .any(|item| item.eq_ignore_ascii_case(key));
                                        let key_owned = key.to_string();
                                        settings_keyboard_control(
                                            div()
                                                .id(("emote-modifier-chip", idx))
                                                .role(Role::Button)
                                                .aria_label(label),
                                            cx,
                                        )
                                            .aria_toggled(if is_enabled {
                                                Toggled::True
                                            } else {
                                                Toggled::False
                                            })
                                            .cursor_pointer()
                                            .px_2()
                                            .py_0p5()
                                            .rounded(Radii::sm())
                                            .border_1()
                                            .border_color(if is_enabled {
                                                colors::accent()
                                            } else {
                                                colors::border_subtle()
                                            })
                                            .bg(if is_enabled {
                                                colors::accent().opacity(0.16)
                                            } else {
                                                colors::bg_surface()
                                            })
                                            .text_size(px(FontSize::SM))
                                            .text_color(if is_enabled {
                                                colors::text_primary()
                                            } else {
                                                colors::text_muted()
                                            })
                                            .on_accessible_activate(cx.listener(
                                                move |_this, _ev, _window, cx| {
                                                    settings::set_emote_modifier_enabled(
                                                        &key_owned,
                                                        !is_enabled,
                                                    );
                                                    cx.notify();
                                                },
                                            ))
                                            .child(label)
                                    }),
                            ),
                    )
                })
                .child(settings_subheading("Providers"))
                .child(crate::components::settings::widgets::setting_toggle_row(SEVENTV_EMOTES, current.enable_seventv_emotes, defaults.enable_seventv_emotes, "Show global, channel, and personal 7TV emotes in chat and picker", stacked, cx, settings::set_enable_seventv_emotes))
                .child(crate::components::settings::widgets::setting_toggle_row(BTTV_EMOTES, current.enable_bttv_emotes, defaults.enable_bttv_emotes, "Show global, channel, and shared BetterTTV emotes in chat and picker", stacked, cx, settings::set_enable_bttv_emotes))
                .child(crate::components::settings::widgets::setting_toggle_row(FFZ_EMOTES, current.enable_ffz_emotes, defaults.enable_ffz_emotes, "Show global and channel FrankerFaceZ emotes in chat and picker", stacked, cx, settings::set_enable_ffz_emotes))
                .child(setting_target(ACCOUNT_EMOTES, action_row(ACCOUNT_EMOTES, "Refetch account-specific emotes for the active login.", stacked, cx)))
                .child(settings_subheading("Badges"))
                .children(TWITCH_BADGE_TOGGLES.map(|(descriptor, group, help)| {
                    crate::components::settings::widgets::setting_toggle_row(
                        descriptor,
                        settings::get_show_twitch_badge_group(group),
                        defaults.shows_twitch_badge_group(group),
                        help,
                        stacked,
                        cx,
                        move |show| settings::set_show_twitch_badge_group(group, show),
                    )
                }))
                .child(crate::components::settings::widgets::setting_toggle_row(FFZ_BADGES, current.show_ffz_badges, defaults.show_ffz_badges, "Show FrankerFaceZ user and channel badges when available", stacked, cx, settings::set_show_ffz_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(BTTV_BADGES, current.show_bttv_badges, defaults.show_bttv_badges, "Show BetterTTV user and channel badges when available", stacked, cx, settings::set_show_bttv_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(BTTV_PRO_BADGES, current.show_bttv_pro_badges, defaults.show_bttv_pro_badges, "Show BetterTTV Pro badges separately from regular BetterTTV badges", stacked, cx, settings::set_show_bttv_pro_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(FFZ_BOT_BADGES, current.show_ffz_bot_badges, defaults.show_ffz_bot_badges, "Show FrankerFaceZ bot badges where provider metadata marks them", stacked, cx, settings::set_show_ffz_bot_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(DANKCHAT_BADGES, settings::get_show_dankchat_badges(), true, "Show DankChat user badges when available", stacked, cx, settings::set_show_dankchat_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(FFZAP_BADGES, settings::get_show_ffzap_badges(), true, "Show FFZ:AP supporter badges when available", stacked, cx, settings::set_show_ffzap_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(CHATSEN_BADGES, settings::get_show_chatsen_badges(), true, "Show Chatsen user badges when available", stacked, cx, settings::set_show_chatsen_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(BLUZYRINO_BADGES, settings::get_show_bluzyrino_badges(), false, "Show Bluzyrino user badges (fetched only when enabled)", stacked, cx, settings::set_show_bluzyrino_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(LIMERINO_BADGES, settings::get_show_limerino_badges(), false, "Show Limerino user badges (fetched only when enabled)", stacked, cx, settings::set_show_limerino_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(JILCHAT_BADGES, settings::get_show_jilchat_badges(), false, "Show JilChat user badges (fetched only when enabled)", stacked, cx, settings::set_show_jilchat_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(BADGEHQ_BADGES, settings::get_show_badgehq_badges(), false, "Show BadgeHQ user badges (fetched only when enabled)", stacked, cx, settings::set_show_badgehq_badges))
                .child(settings_subheading("Cosmetics"))
                .child(setting_target(SEVENTV_NAME_PAINTS, crate::components::settings::widgets::setting_compact_row(
                    SEVENTV_NAME_PAINTS.id,
                    SEVENTV_NAME_PAINTS.label,
                    Some("Show complete username paints, including gradients, images, shadows, and strokes"),
                    labelled_toggle(
                        SharedString::from(format!("toggle-{}", SEVENTV_NAME_PAINTS.control_id)),
                        SEVENTV_NAME_PAINTS.label,
                        current.show_seventv_name_paints && current.show_seventv_paint_shadows,
                        cx,
                        |enabled, cx| {
                            settings::set_show_seventv_paint_shadows(enabled);
                            settings::set_show_seventv_name_paints(enabled);
                            cx.notify();
                        },
                    ),
                    paints_modified,
                    paints_modified.then(|| setting_reset(
                        "reset-7tv-name-paints",
                        SEVENTV_NAME_PAINTS.label,
                        cx,
                        move |cx| {
                            settings::set_show_seventv_name_paints(defaults.show_seventv_name_paints);
                            settings::set_show_seventv_paint_shadows(defaults.show_seventv_paint_shadows);
                            cx.notify();
                        },
                    )),
                    stacked,
                )))
                .child(crate::components::settings::widgets::setting_toggle_row(SEVENTV_COSMETIC_BADGES, current.show_seventv_cosmetic_badges, defaults.show_seventv_cosmetic_badges, "Render 7TV cosmetic badges in chat and user cards", stacked, cx, settings::set_show_seventv_cosmetic_badges))
                .child(crate::components::settings::widgets::setting_toggle_row(SEVENTV_PROFILE_AVATARS, current.show_seventv_profile_avatars, defaults.show_seventv_profile_avatars, "Use 7TV profile avatar images in user cards", stacked, cx, settings::set_show_seventv_profile_avatars))
                .when(!hidden_paints.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(FontSize::SM))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors::text_secondary())
                                    .child(format!("Hidden 7TV paints ({})", hidden_paints.len())),
                            )
                            .children(hidden_paints.iter().enumerate().map(|(idx, paint_id)| {
                                let paint_id_owned = paint_id.clone();
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_2()
                                    .py_1()
                                    .rounded(Radii::sm())
                                    .bg(colors::bg_surface())
                                    .child(
                                        div()
                                            .text_size(px(FontSize::SM))
                                            .text_color(colors::text_secondary())
                                            .child(paint_id.clone()),
                                    )
                                    .child(action_button_keyed(
                                        format!("unhide-7tv-paint-{}", idx),
                                        "Show",
                                        false,
                                        cx,
                                        move |cx| {
                                            settings::unhide_seventv_paint(&paint_id_owned);
                                            cx.notify();
                                        },
                                    ))
                            })),
                    )
                })
        },
    )
}

/// Per-emote "Show as text" / "Use still image" rules, added from an emote's
/// context menu in chat: a rule-count summary row, last in the Emotes group,
/// that opens the rule list.
pub fn render_emote_display_rules<T: 'static>(
    ui: &mut SettingsPageUi,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let rules = settings::get_emote_display_rules();
    let summary = match rules.len() {
        0 => "None".to_string(),
        1 => "1 rule".to_string(),
        count => format!("{count} rules"),
    };
    let disclosure = ui.disclosure(EMOTE_RULES_DISCLOSURE, cx);

    settings_summary_disclosure(
        EMOTE_RULES_DISCLOSURE,
        EMOTE_DISPLAY_RULES.label,
        &summary,
        &disclosure,
        cx,
        move |cx| {
            settings_group_contents(
                "chat-emote-display-rules-list",
                EMOTE_DISPLAY_RULES.label,
                false,
                setting_target(
                    EMOTE_DISPLAY_RULES,
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(rules.is_empty(), |list| {
                            list.child(empty_state(
                                "Right-click an emote in chat to show it as text or as a still image.",
                            ))
                        })
                        .children(
                            rules
                                .into_iter()
                                .map(|rule| render_emote_rule_row(rule, cx)),
                        ),
                ),
            )
        },
    )
}

fn render_emote_rule_row<T: 'static>(
    rule: EmoteDisplayRule,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let (scope_label, scope_key) = match &rule.scope {
        EmoteRuleScope::Everywhere => ("Everywhere".to_string(), "*".to_string()),
        EmoteRuleScope::Channel(login) => (format!("#{login}"), format!("#{login}")),
    };
    let provider_label = match rule.emote.provider.as_str() {
        "SevenTV" => "7TV",
        provider => provider,
    }
    .to_string();
    // Raw, unslugged identity: provider and id are case-sensitive, and the
    // scope key keeps Everywhere distinct from a channel named "everywhere".
    let key = format!("{}:{}:{}", rule.emote.provider, rule.emote.id, scope_key);
    let active = rule.show_as_text || rule.still_image;
    let text_toggle = render_emote_rule_flag(
        &rule,
        EmoteDisplayFlag::ShowAsText,
        format!("emote-rule-text:{key}"),
        "Show as text",
        format!("Show {} as text, {}", rule.emote.name, scope_label),
        cx,
    );
    let still_toggle = render_emote_rule_flag(
        &rule,
        EmoteDisplayFlag::StillImage,
        format!("emote-rule-still:{key}"),
        "Use still image",
        format!("Use a still image for {}, {}", rule.emote.name, scope_label),
        cx,
    );
    let chip = |label: String| {
        div()
            .px_1p5()
            .py_0p5()
            .rounded(Radii::sm())
            .bg(colors::bg_surface())
            .border_1()
            .border_color(colors::border())
            .text_size(px(FontSize::SM))
            .text_color(colors::text_secondary())
            .child(label)
    };
    let (emote, scope) = (rule.emote.clone(), rule.scope.clone());

    div()
        .w_full()
        .p_3()
        .bg(colors::bg_elevated())
        .rounded(Radii::md())
        .border_1()
        .border_color(colors::border())
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(FontSize::MD))
                        .font_family(echo_chat_render::text_run_intern::mono_font_family())
                        .whitespace_normal()
                        .text_color(if active {
                            colors::text_primary()
                        } else {
                            colors::text_muted()
                        })
                        .child(rule.emote.name.clone()),
                )
                .child(chip(provider_label))
                .child(chip(scope_label)),
        )
        .child(text_toggle)
        .child(still_toggle)
        .child(action_button_keyed(
            format!("delete-emote-rule:{key}"),
            "Delete",
            true,
            cx,
            move |cx| {
                settings::remove_emote_display_rule(&emote, &scope);
                cx.notify();
            },
        ))
}

/// One rule flag switch. The switch carries the accessible name; the visible
/// caption beside it is plain text. The switch writes only its own flag, so a
/// row rendered before another change cannot overwrite the other flag.
fn render_emote_rule_flag<T: 'static>(
    rule: &EmoteDisplayRule,
    flag: EmoteDisplayFlag,
    id: String,
    caption: &'static str,
    accessible_label: String,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let is_on = match flag {
        EmoteDisplayFlag::ShowAsText => rule.show_as_text,
        EmoteDisplayFlag::StillImage => rule.still_image,
    };
    let (emote, scope) = (rule.emote.clone(), rule.scope.clone());
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(labelled_toggle(
            SharedString::from(id),
            &accessible_label,
            is_on,
            cx,
            move |enabled, cx| {
                settings::set_emote_display_rule_flag(&emote, &scope, flag, enabled);
                cx.notify();
            },
        ))
        .child(
            div()
                .text_size(px(FontSize::SM))
                .text_color(colors::text_secondary())
                .child(caption),
        )
}

fn action_row<T: 'static>(
    descriptor: SettingDescriptor,
    help: &'static str,
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    crate::components::settings::widgets::setting_compact_row(
        descriptor.id,
        descriptor.label,
        Some(help),
        action_button_keyed("emotes-account-refresh", "Refresh", false, cx, |cx| {
            backend::refresh_authenticated_user_emotes_async();
            cx.notify();
        }),
        false,
        None,
        stacked,
    )
}

fn emoji_style_name(style: EmojiStyle) -> &'static str {
    match style {
        EmojiStyle::Twemoji => "Twemoji",
        EmojiStyle::Noto => "Noto",
        EmojiStyle::Native => "Native",
    }
}

fn emoji_style_from_name(value: &str) -> EmojiStyle {
    match value {
        "Noto" => EmojiStyle::Noto,
        "Native" => EmojiStyle::Native,
        _ => EmojiStyle::Twemoji,
    }
}
