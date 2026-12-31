//! Styles of the settings dialogs.

use super::*;

use iced::widget::{button, container};
use iced::Theme;

/// Left category entry of the settings dialogs: a neutral nav row.
pub fn settings_nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    nav_row(active)
}

/// Card that groups the rows of one settings section.
pub fn settings_group(theme: &Theme) -> container::Style {
    surface(theme)
}
