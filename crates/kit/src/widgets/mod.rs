//! Domain-free widgets. Every function draws with tokens from [`crate::theme`]
//! and the palette, so plugin screens look identical without custom styling.
//!
//! Page anatomy (top to bottom): [`page_header`] (title · counter … actions),
//! optional [`add_bar`], then [`card`]s or a
//! [`list_card`] whose rows come from [`row`].
pub use crate::icons::Icon;
pub use crate::palette::Tone;
pub(crate) use crate::theme::{self, CONTROL, INSET, RADIUS, RADIUS_CONTROL};
pub(crate) use egui::{
    Align, Color32, FontId, Layout, Rect, Response, RichText, Sense, Stroke, Ui, pos2, vec2,
};
pub(crate) use std::fmt::Display;

mod buttons;
mod format;
mod icon_buttons;
mod inputs;
mod layout;
mod page;
mod pieces;
mod properties;
mod settings;
mod table;
mod text;

pub use buttons::*;
pub use format::*;
pub use icon_buttons::*;
pub use inputs::*;
pub use layout::*;
pub use page::*;
pub use pieces::*;
pub use properties::*;
pub use settings::*;
pub use table::*;
pub use text::*;
