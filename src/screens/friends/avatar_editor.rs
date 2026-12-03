//! Profile-photo crop editor state (pan / zoom with a throttled CPU preview).

use super::*;

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::image::Handle as ImageHandle;
use iced::{Point, Task};
use ::image::RgbaImage;

use crate::media::avatar::{self, CropView};

/// Profile-photo crop editor: the decoded source plus pan/zoom, with a CPU-rendered preview.
#[derive(Debug)]
pub(super) struct AvatarEditor {
    /// Full-resolution source (<= 1024 px), used for the final encode. `view` works in its pixels.
    pub(super) src: Arc<RgbaImage>,
    /// Downscaled copy the live preview is rendered from.
    pub(super) work: Arc<RgbaImage>,
    pub(super) view: CropView,
    pub(super) preview: ImageHandle,
    pub(super) dragging: bool,
    pub(super) last: Option<Point>,
    /// The view changed since the preview was last rendered.
    pub(super) dirty: bool,
    pub(super) last_render: Instant,
    /// A `CropFlush` is already scheduled.
    pub(super) flush_pending: bool,
    /// The save is being encoded on a worker thread.
    pub(super) saving: bool,
}

/// Minimum time between two preview renders while dragging.
pub(super) const PREVIEW_INTERVAL: Duration = Duration::from_millis(16);

impl AvatarEditor {
    pub(super) fn new(src: Arc<RgbaImage>) -> Option<Self> {
        let view = CropView::new(src.width(), src.height());
        let work = avatar::working_copy(&src);
        let preview = Self::render(&src, &work, &view)?;
        Some(Self {
            src,
            work,
            view,
            preview,
            dragging: false,
            last: None,
            dirty: false,
            last_render: Instant::now(),
            flush_pending: false,
            saving: false,
        })
    }

    pub(super) fn render(src: &RgbaImage, work: &RgbaImage, view: &CropView) -> Option<ImageHandle> {
        let rect = view.rect().map_to((src.width(), src.height()), (work.width(), work.height()));
        let img = avatar::render_preview(work, rect)?;
        Some(ImageHandle::from_rgba(img.width(), img.height(), img.into_raw()))
    }

    pub(super) fn refresh(&mut self) {
        if let Some(h) = Self::render(&self.src, &self.work, &self.view) {
            self.preview = h;
        }
        self.dirty = false;
        self.last_render = Instant::now();
    }

    /// Renders now if the last render is old enough, else makes sure a flush is scheduled.
    pub(super) fn refresh_throttled(&mut self) -> Task<Message> {
        self.dirty = true;
        let age = self.last_render.elapsed();
        if age >= PREVIEW_INTERVAL {
            self.refresh();
            Task::none()
        } else if !self.flush_pending {
            self.flush_pending = true;
            Task::perform(tokio::time::sleep(PREVIEW_INTERVAL - age), |_| Message::CropFlush)
        } else {
            Task::none()
        }
    }

    pub(super) fn zoom_to(&mut self, zoom: f32) {
        self.view.set_zoom(zoom);
        self.refresh();
    }
}
