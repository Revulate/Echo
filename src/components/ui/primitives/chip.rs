use crate::components::ui::ButtonExt;
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Sizes, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

/// Height of a [`ChipSize::Sm`] chip and of a [`count_pill`]: a badge that
/// sits beside 13-14px text without raising its line.
const CHIP_SM_HEIGHT: f32 = 16.0;
const CHIP_BORDER: f32 = Spacing::HAIRLINE;

/// What a chip reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipTone {
    /// Metadata and inactive states (OFFLINE, a follower count).
    Neutral,
    /// Unread counts and accent-coloured shortcuts.
    Accent,
    /// LIVE and other red states.
    Live,
    Success,
    Warning,
}

impl ChipTone {
    /// The tone's colour; washes and borders are this at a fixed alpha.
    fn ink(self) -> Hsla {
        match self {
            Self::Neutral => colors::text_secondary(),
            Self::Accent => colors::accent(),
            Self::Live => colors::signal_red(),
            Self::Success => colors::success(),
            Self::Warning => colors::warning(),
        }
    }

    fn fill(self) -> Hsla {
        match self {
            Self::Neutral => colors::bg_elevated(),
            tone => tone.ink().opacity(colors::CHIP_WASH_ALPHAS[0]),
        }
    }

    fn border(self) -> Hsla {
        match self {
            Self::Neutral => colors::border_subtle(),
            tone => tone.ink().opacity(0.32),
        }
    }

    /// The tone's text colour, qualified against its washes.
    fn foreground(self) -> Hsla {
        let (preferred, rest_fill) = match self {
            Self::Neutral => (colors::text_secondary(), Some(colors::bg_elevated())),
            Self::Accent => (colors::accent_text(), None),
            tone => (tone.ink(), None),
        };
        colors::chip_foreground(self.ink(), preferred, rest_fill)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChipSize {
    /// 16px, 11px semibold text: status badges beside a name or title.
    #[default]
    Sm,
    /// 22px (`Sizes::CONTROL_XS`), 12px text: metadata and chip buttons.
    Md,
}

impl ChipSize {
    const fn height(self) -> f32 {
        match self {
            Self::Sm => CHIP_SM_HEIGHT,
            Self::Md => Sizes::CONTROL_XS,
        }
    }
}

/// A non-interactive chip: no pointer cursor, no hover.
///
/// Returns a plain `Div`, so a caller may add an id and a tooltip or override
/// any style; an interactive chip is [`chip_button`]. A chip keeps its width
/// by default; one whose text may outgrow its row opts in with
/// `.flex_shrink_1().min_w_0()` and then ends in an ellipsis.
pub fn chip(label: impl Into<SharedString>, tone: ChipTone, size: ChipSize) -> Div {
    let height = size.height();
    div()
        .h(px(height))
        .px(px(Spacing::XS_PLUS))
        .flex()
        .flex_shrink_0()
        .items_center()
        .rounded(Radii::sm())
        .bg(tone.fill())
        .border(px(CHIP_BORDER))
        .border_color(tone.border())
        .whitespace_nowrap()
        .line_height(px(height - 2.0 * CHIP_BORDER))
        .map(|chip| match size {
            ChipSize::Sm => chip
                .text_size(px(FontSize::XS))
                .font_weight(FontWeight::SEMIBOLD),
            ChipSize::Md => chip
                .text_size(px(FontSize::SM))
                .font_weight(FontWeight::MEDIUM),
        })
        .text_color(tone.foreground())
        .child(div().min_w_0().truncate().child(label.into()))
}

/// A round count badge ("3", "99+") at the small chip height.
pub fn count_pill(label: impl Into<SharedString>, tone: ChipTone) -> Div {
    div()
        .flex_shrink_0()
        .min_w(px(CHIP_SM_HEIGHT))
        .h(px(CHIP_SM_HEIGHT))
        .line_height(px(CHIP_SM_HEIGHT))
        .px(px(Spacing::XS))
        .flex()
        .items_center()
        .justify_center()
        .rounded(Radii::full())
        .bg(tone.fill())
        .text_size(px(FontSize::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(tone.foreground())
        .child(label.into())
}

/// A chip that acts like a button (see [`ButtonExt::on_accessible_activate`]):
/// its tone deepens on hover and press, with no opacity fade on the label.
/// Do not add `.hover(..)` or `.active(..)` to it.
pub fn chip_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: ChipTone,
    size: ChipSize,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let ink = tone.ink();
    chip(label.clone(), tone, size)
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .cursor_pointer()
        .on_accessible_activate(handler)
        .hover(move |style| style.bg(ink.opacity(colors::CHIP_WASH_ALPHAS[1])))
        .active(move |style| style.bg(ink.opacity(colors::CHIP_WASH_ALPHAS[2])))
}
