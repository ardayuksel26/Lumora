//! App logo: decoded once from the embedded PNG, shared by the window icon and the in-app
//! `image` widgets.

use std::sync::LazyLock;

use iced::widget::image::Handle;
use iced::window::{self, Icon};

const LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");

/// Decoded RGBA pixels (width, height, data), or `None` if the embedded PNG is broken.
static LOGO_RGBA: LazyLock<Option<(u32, u32, Vec<u8>)>> = LazyLock::new(|| {
    match image::load_from_memory_with_format(LOGO_PNG, image::ImageFormat::Png) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            let (w, h) = rgba.dimensions();
            Some((w, h, rgba.into_raw()))
        }
        Err(e) => {
            tracing::warn!("logo decode failed: {e}");
            None
        }
    }
});

/// Cached image handle for the logo widgets (built once, cheap to clone).
static LOGO_HANDLE: LazyLock<Handle> = LazyLock::new(|| match LOGO_RGBA.as_ref() {
    Some((w, h, px)) => Handle::from_rgba(*w, *h, px.clone()),
    None => Handle::from_rgba(1, 1, vec![0, 0, 0, 0]),
});

pub fn logo_handle() -> Handle {
    LOGO_HANDLE.clone()
}

/// A square logo image of `size` logical pixels.
pub fn logo(size: f32) -> iced::widget::Image<Handle> {
    iced::widget::image(logo_handle()).width(size).height(size)
}

/// Window (title bar / taskbar) icon. Never panics; logs and returns `None` on failure.
pub fn window_icon() -> Option<Icon> {
    let (w, h, px) = LOGO_RGBA.as_ref()?;
    match window::icon::from_rgba(px.clone(), *w, *h) {
        Ok(icon) => Some(icon),
        Err(e) => {
            tracing::warn!("window icon failed: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_decodes_and_is_square() {
        let (w, h, px) = LOGO_RGBA.as_ref().expect("logo decodes");
        assert_eq!(w, h);
        assert_eq!(px.len(), (*w as usize) * (*h as usize) * 4);
    }

    #[test]
    fn window_icon_is_some() {
        assert!(window_icon().is_some());
    }
}
