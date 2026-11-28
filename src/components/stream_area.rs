//! The large 16:9 stream surface. Self-contained: later this will host a wgpu
//! shader widget that renders video frames; callers only place `view()`.

use iced::widget::{button, column, container, responsive, text};
use iced::{Element, Length, Size, alignment};

use crate::theme;

const ASPECT: f32 = 16.0 / 9.0;

/// Largest 16:9 size that fits in `available`.
fn fit_16_9(available: Size) -> Size {
    let w = available.width.min(available.height * ASPECT).max(0.0);
    Size::new(w, w / ASPECT)
}

pub fn view<'a, M: Clone + 'a>() -> Element<'a, M> {
    responsive(|available| {
        let size = fit_16_9(available);
        let placeholder = column![
            text("Henüz kimse yayın yapmıyor").size(20).font(theme::FONT_BOLD),
            text("Biri ekranını paylaştığında yayın burada görünecek.")
                .size(14)
                .style(theme::muted),
            button(text("Ekran paylaş").size(14))
                .padding([10, 20])
                .style(theme::primary_button),
            text("yakında").size(12).style(theme::muted),
        ]
        .spacing(10)
        .align_x(alignment::Horizontal::Center);

        container(
            container(placeholder)
                .center(Length::Fill)
                .width(size.width)
                .height(size.height)
                .style(theme::stage),
        )
        .center(Length::Fill)
        .into()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_within_bounds() {
        let s = fit_16_9(Size::new(1600.0, 400.0));
        assert!((s.height - 400.0).abs() < 0.01 && s.width <= 1600.0);
        let s = fit_16_9(Size::new(800.0, 900.0));
        assert!((s.width - 800.0).abs() < 0.01 && s.height < 900.0);
    }
}
