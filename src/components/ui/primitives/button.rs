use crate::components::ui::{ButtonExt, focus_ring};
use crate::theme::colors::{self, ControlColors};
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Sizes, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

/// The four button treatments. Their state colours live in `theme::colors`
/// ([`colors::primary_control`] and siblings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Accent fill: the one call to action of a surface.
    Primary,
    /// Outlined and neutral.
    #[default]
    Secondary,
    /// No chrome until hovered; toolbars and icon buttons.
    Ghost,
    /// Red fill for an action that destroys or removes something.
    Danger,
}

impl ButtonVariant {
    fn colors(self) -> ControlColors {
        match self {
            Self::Primary => colors::primary_control(),
            Self::Secondary => colors::secondary_control(),
            Self::Ghost => colors::ghost_control(),
            Self::Danger => colors::danger_control(),
        }
    }

    fn is_filled(self) -> bool {
        matches!(self, Self::Primary | Self::Danger)
    }
}

const BUTTON_BORDER_PX: f32 = Spacing::HAIRLINE;
const BUTTON_GAP_PX: f32 = Spacing::XS;

/// Heights from the control-height tokens (`Sizes::CONTROL_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// 22px: inline actions in dense rows and headers.
    Xs,
    /// 24px: toolbars and compact rows.
    Sm,
    /// 28px: standard buttons.
    #[default]
    Md,
    /// 32px: dialog and empty-state actions.
    Lg,
}

impl ButtonSize {
    /// Width of a button of this size whose content is `parts` (icon, label
    /// and trailing children, in px) laid out with the button's gap.
    pub const fn width_for(self, parts: &[f32]) -> f32 {
        let mut width = 2.0 * (self.padding_x() + BUTTON_BORDER_PX);
        let mut index = 0;
        while index < parts.len() {
            if index > 0 {
                width += BUTTON_GAP_PX;
            }
            width += parts[index];
            index += 1;
        }
        width
    }

    pub const fn height(self) -> f32 {
        match self {
            Self::Xs => Sizes::CONTROL_XS,
            Self::Sm => Sizes::CONTROL_SM,
            Self::Md => Sizes::CONTROL_MD,
            Self::Lg => Sizes::CONTROL_LG,
        }
    }

    const fn padding_x(self) -> f32 {
        match self {
            Self::Xs => Spacing::XS_PLUS,
            Self::Sm => Spacing::SM,
            Self::Md => Spacing::SM_PLUS,
            Self::Lg => Spacing::MD,
        }
    }

    const fn text_size(self) -> f32 {
        match self {
            Self::Xs | Self::Sm | Self::Md => FontSize::SM,
            Self::Lg => FontSize::BASE,
        }
    }

    pub const fn icon_size(self) -> f32 {
        match self {
            Self::Xs => Sizes::ICON_XS,
            Self::Sm | Self::Md => Sizes::ICON_SM,
            Self::Lg => Sizes::ICON_MD,
        }
    }
}

/// A button with a label, an optional leading icon, or only an icon.
///
/// Behaviour is [`ButtonExt`]'s: a completed left click, Enter or Space while
/// focused, or the accessibility Click action runs the handler; the button is
/// a tab stop with the shared focus ring and carries `Role::Button` and an
/// accessible name. A disabled button ([`Button::on_accessible_activate_if`]
/// with `false`) is announced as disabled, is not a tab stop and has no hover
/// or pressed style.
///
/// The button owns its hover, pressed and focus styles and its activation, so
/// it implements only `Styled` and `ParentElement` and offers the few
/// interactive methods call sites need (`on_hover`, `aria_label`,
/// `aria_description`) itself: `.hover(..)`, a second activation handler or
/// `ButtonExt::disabled_button` cannot reach it. Any style set on it (a fixed
/// width, `.relative()`, a text colour) overrides the variant's at render,
/// whatever the call order, but the open, toggled and disabled states
/// override those again. Children added with `.child(..)` follow the label,
/// for counts and badges.
#[derive(IntoElement)]
pub struct Button {
    base: Stateful<Div>,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    variant: ButtonVariant,
    size: ButtonSize,
    selected: bool,
    disabled: bool,
    disabled_tab_stop: bool,
    surface: Option<Hsla>,
    children: Vec<AnyElement>,
}

impl Button {
    /// A text button. `label` is also its accessible name.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        Self::with_base(
            div().id(id).role(Role::Button).aria_label(label.clone()),
            Some(label),
            None,
        )
    }

    /// A square button that shows only `icon` (an `icons/*.svg` path).
    /// `label` is its accessible name.
    pub fn icon_only(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::with_base(
            div().id(id).role(Role::Button).aria_label(label),
            None,
            Some(icon),
        )
    }

    /// A square button whose content comes from `.child(..)`, such as an
    /// avatar. `label` is its accessible name.
    pub fn square(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::with_base(
            div().id(id).role(Role::Button).aria_label(label),
            None,
            None,
        )
    }

    fn with_base(
        base: Stateful<Div>,
        label: Option<SharedString>,
        icon: Option<&'static str>,
    ) -> Self {
        Self {
            base,
            label,
            icon,
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            selected: false,
            disabled: false,
            disabled_tab_stop: false,
            surface: None,
            children: Vec::new(),
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// An `icons/*.svg` path drawn before the label.
    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A button that opens a panel, menu or prompt: while `open` it shows the
    /// accent wash and assistive technology hears it as expanded.
    pub fn expanded(mut self, open: bool) -> Self {
        self.selected = open;
        self.base = self.base.aria_expanded(open);
        self
    }

    /// An on/off button (show the pinned message): while `on` it shows the
    /// accent wash and assistive technology hears it as pressed.
    pub fn toggled(mut self, on: bool) -> Self {
        self.selected = on;
        self.base = self.base.aria_toggled(if on {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        });
        self
    }

    /// The opaque surface the button sits on, which its focus ring is
    /// qualified against. Defaults to `bg_surface`.
    pub fn surface(mut self, surface: Hsla) -> Self {
        self.surface = Some(surface);
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.base = self.base.aria_label(label);
        self
    }

    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.base = self.base.aria_description(description);
        self
    }

    /// Hover enter and leave, for tooltips. The hover style stays the
    /// variant's.
    pub fn on_hover(mut self, listener: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.base = self.base.on_hover(listener);
        self
    }

    /// [`ButtonExt::on_accessible_activate`]; the pressed style stays the
    /// variant's own instead of the shared opacity fade.
    pub fn on_accessible_activate(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.base = self.base.on_accessible_activate(handler);
        self
    }

    /// [`Button::on_accessible_activate`] when `enabled`, otherwise a
    /// disabled button.
    pub fn on_accessible_activate_if(
        self,
        enabled: bool,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        if enabled {
            self.on_accessible_activate(handler)
        } else {
            Self {
                disabled: true,
                ..self
            }
        }
    }

    /// [`ButtonExt::disabled_tab_stop`]: a disabled button that keeps keyboard
    /// focus, for one waiting on the request it started.
    pub fn disabled_tab_stop(self) -> Self {
        Self {
            disabled: true,
            disabled_tab_stop: true,
            ..self
        }
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            mut base,
            label,
            icon,
            variant,
            size,
            selected,
            disabled,
            disabled_tab_stop,
            surface,
            children,
        } = self;
        let caller_style = std::mem::take(base.style());
        let mut state = variant.colors();
        let height = px(size.height());
        let mut button = base
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(BUTTON_GAP_PX))
            .h(height)
            .map(|button| {
                if label.is_some() {
                    button.px(px(size.padding_x()))
                } else {
                    button.w(height)
                }
            })
            .rounded(Radii::sm())
            .border(px(BUTTON_BORDER_PX))
            .border_color(state.border)
            .bg(state.fill)
            .whitespace_nowrap()
            .text_size(px(size.text_size()))
            .font_weight(if variant.is_filled() {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(state.foreground);
        button.style().refine(&caller_style);

        if disabled {
            state = colors::disabled_control(variant.is_filled());
            button = button
                .map(|button| {
                    if disabled_tab_stop {
                        button.disabled_tab_stop()
                    } else {
                        button.disabled_button()
                    }
                })
                // The disabled colours replace `disabled_button`'s fade.
                .opacity(1.0)
                .bg(state.fill)
                .text_color(state.foreground)
                .when(variant == ButtonVariant::Secondary, |button| {
                    button.border_color(state.border)
                });
        } else {
            if selected && !variant.is_filled() {
                state = colors::selected_control();
                button = button.bg(state.fill).text_color(state.foreground);
            }
            let (hover, pressed) = (state.hover_fill, state.pressed_fill);
            // A ring in the accent would merge with an accent fill, so a
            // filled button's ring is qualified against the fill instead.
            let ring = focus_ring(if variant.is_filled() {
                state.fill
            } else {
                surface.unwrap_or_else(colors::bg_surface)
            });
            // Set after the activation handler: GPUI keeps one pressed and one
            // focus style per element, so these replace `PressToClick`'s
            // opacity fade and `ButtonExt`'s ring on `bg_surface`.
            button = button
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .active(move |style| style.bg(pressed))
                .focus_visible(move |style| style.shadow(ring));
        }

        let foreground = button.text_style().color.unwrap_or(state.foreground);
        button
            .when_some(icon, |button, icon| {
                button.child(
                    svg()
                        .path(icon)
                        .size(px(size.icon_size()))
                        .flex_shrink_0()
                        .text_color(foreground),
                )
            })
            .when_some(label, |button, label| button.child(label))
            .children(children)
    }
}
