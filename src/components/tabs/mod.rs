//! Tab components
//!
//! Tab bar and tab item components with multiple themes.

mod benchmark_hooks;
mod tab_bar_renderer;

pub use tab_bar_renderer::{
    InlineTabDemand, TabBarActiveSplitChanged, TabBarRenderer, TabColumn, TabColumnSide,
};
