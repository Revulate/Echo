//! Stateless visual builders: [`Button`], chips ([`chip`], [`count_pill`],
//! [`chip_button`]) and [`EmptyState`].
//!
//! Every new button, chip and empty state uses these, so padding, height,
//! radius and the hover, pressed, selected and disabled colours are decided
//! once (sizes from `theme::tokens`, state colours from `theme::colors`).
//! They add no entity, timer or repaint of their own.

mod button;
mod chip;
mod empty_state;

pub use button::{Button, ButtonSize, ButtonVariant};
pub use chip::{ChipSize, ChipTone, chip, chip_button, count_pill};
pub use empty_state::EmptyState;
