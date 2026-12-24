//! Per-canvas layout mode: whether rows carry inline moderation buttons or the
//! name of their channel, and how large they are next to the chat font size
//! setting.
//!
//! Moderation mode is a split setting and the stream overlay has its own text
//! size, but rows are shaped by shared code and cached across canvases. The
//! rendering canvas therefore enters its mode for the layouts built and the
//! rows painted during its frame, and async jobs carry the mode they were
//! requested with, like [`super::layout_scale`].

use super::layout::LayoutMode;
use std::cell::Cell;

thread_local! {
    static CURRENT: Cell<LayoutMode> = Cell::new(LayoutMode::default());
}

#[inline]
pub fn current() -> LayoutMode {
    CURRENT.with(Cell::get)
}

#[inline]
fn text_scale() -> f32 {
    f32::from(current().text_scale_percent) / 100.0
}

/// The chat font scale of the canvas being shaped or painted.
#[inline]
pub fn font_scale() -> f32 {
    crate::backend::settings::get_font_scale() * text_scale()
}

/// The device scale to choose emote images for: larger rows need the same
/// extra pixels a denser display does.
#[inline]
pub fn image_scale() -> f32 {
    super::layout_scale::current() * text_scale()
}

/// Shape and paint rows for `mode` on this thread until the guard drops.
#[must_use]
pub fn enter(mode: LayoutMode) -> ModeScope {
    ModeScope {
        previous: CURRENT.with(|current| current.replace(mode)),
    }
}

pub struct ModeScope {
    previous: LayoutMode,
}

impl Drop for ModeScope {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.previous));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_canvas_text_size_applies_only_inside_its_scope() {
        let setting = font_scale();
        let images = image_scale();
        {
            let _overlay = enter(LayoutMode {
                text_scale_percent: 150,
                ..LayoutMode::default()
            });
            assert!((font_scale() - setting * 1.5).abs() < 1e-4);
            assert!((image_scale() - images * 1.5).abs() < 1e-4);
            {
                let _split = enter(LayoutMode::default());
                assert_eq!(font_scale(), setting);
            }
            assert!((font_scale() - setting * 1.5).abs() < 1e-4);
        }
        assert_eq!(font_scale(), setting);
    }
}
