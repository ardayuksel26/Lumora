//! wgpu pipeline that uploads NV12 planes and converts them to RGB on the GPU.
//!
//! One pipeline object is shared by every video widget on screen, so all GPU
//! state that depends on the stream (textures, bind group, uniforms) lives in a
//! per-instance record keyed by the [`FrameSink`] id. Instances that were not
//! drawn during a frame are dropped in `trim`.

use std::collections::HashMap;
use std::sync::Arc;

use iced::widget::shader::{self, Viewport};
use iced::wgpu;
use iced::{Element, Event, Length, Rectangle, mouse, window};
use lumora_proto::VideoFrame;

use super::{FrameSink, Pace, Pacer, VideoStyle, layout_rects};

/// A video surface filling its parent; `style` picks letterbox / cover / mirror / rounded / ambient.
pub fn view_styled<'a, M: 'a>(sink: &FrameSink, style: VideoStyle) -> Element<'a, M> {
    shader::Shader::new(VideoProgram { sink: sink.clone(), style }).width(Length::Fill).height(Length::Fill).into()
}

struct VideoProgram {
    sink: FrameSink,
    style: VideoStyle,
}

/// Per-widget state: which frame was last seen and when to look again.
#[derive(Default)]
struct PollState {
    seen: u64,
    pacer: Pacer,
}

impl<M> shader::Program<M> for VideoProgram {
    type State = PollState;
    type Primitive = VideoPrimitive;

    /// New frames redraw the widget without any `Message`: on every
    /// `RedrawRequested` the widget checks the sink for a newer frame id and asks
    /// iced for the next redraw itself (`Action::request_redraw_at`, applied via
    /// `Shell::request_redraw_at`). Polling continues only while frames keep
    /// arriving; the wakeup subscription restarts it after an idle gap.
    fn update(
        &self,
        state: &mut PollState,
        event: &Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<shader::Action<M>> {
        let Event::Window(window::Event::RedrawRequested(now)) = event else { return None };
        let latest = self.sink.latest_id().unwrap_or(0);
        let new_frame = latest > state.seen;
        state.seen = state.seen.max(latest);
        match state.pacer.on_redraw(*now, new_frame) {
            Pace::PollAt(at) => {
                self.sink.mark_polled(Pacer::guarantee(*now, at));
                Some(shader::Action::request_redraw_at(at))
            }
            Pace::Stop => {
                self.sink.stop_polled();
                // A frame may have landed while the subscription still thought we were polling.
                (self.sink.latest_id().unwrap_or(0) > state.seen).then(shader::Action::request_redraw)
            }
        }
    }

    fn draw(&self, _state: &PollState, _cursor: mouse::Cursor, _bounds: Rectangle) -> VideoPrimitive {
        // Read the newest frame at draw time, not at view time.
        VideoPrimitive { sink: self.sink.clone(), frame: self.sink.latest(), style: self.style }
    }
}

#[derive(Debug)]
struct VideoPrimitive {
    sink: FrameSink,
    frame: Option<(u64, Arc<VideoFrame>)>,
    style: VideoStyle,
}

/// True when the plane buffers are large enough for the declared geometry.
fn frame_is_valid(f: &VideoFrame) -> bool {
    if f.width == 0 || f.height == 0 {
        return false;
    }
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let need = |stride: u32, row_bytes: usize, rows: usize| stride as usize * (rows - 1) + row_bytes;
    f.y_stride as usize >= w
        && f.uv_stride as usize >= cw * 2
        && f.y.len() >= need(f.y_stride, w, h)
        && f.uv.len() >= need(f.uv_stride, cw * 2, ch)
}

struct Gpu {
    width: u32,
    height: u32,
    y_tex: wgpu::Texture,
    uv_tex: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Everything one video widget needs on the GPU.
struct Instance {
    params: wgpu::Buffer,
    gpu: Option<Gpu>,
    uploaded_id: u64,
    /// Prepared during the current frame; cleared by `trim`.
    used: bool,
}

struct VideoPipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    srgb_target: bool,
    instances: HashMap<u64, Instance>,
}

/// Size of the uniform buffer in bytes (4 x vec4).
const PARAMS_SIZE: u64 = 64;

impl VideoPipeline {
    fn create_gpu(&self, device: &wgpu::Device, params: &wgpu::Buffer, width: u32, height: u32) -> Gpu {
        let plane = |label, format, w, h| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let y_tex = plane("lumora-video-y", wgpu::TextureFormat::R8Unorm, width, height);
        let uv_tex = plane("lumora-video-uv", wgpu::TextureFormat::Rg8Unorm, width.div_ceil(2), height.div_ceil(2));
        let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lumora-video-bind"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&y_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&uv_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        Gpu { width, height, y_tex, uv_tex, bind_group }
    }
}

fn write_plane(queue: &wgpu::Queue, tex: &wgpu::Texture, data: &[u8], stride: u32, width: u32, height: u32) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: Some(height) },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
}

impl shader::Pipeline for VideoPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lumora-video-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("video.wgsl").into()),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lumora-video-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lumora-video-pl"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lumora-video-pipeline"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // The shader outputs premultiplied alpha (rounded corners, glow).
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lumora-video-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipeline, layout, sampler, srgb_target: format.is_srgb(), instances: HashMap::new() }
    }

    /// End of a frame: forget widgets that were not on screen.
    fn trim(&mut self) {
        self.instances.retain(|_, i| std::mem::take(&mut i.used));
    }
}

impl shader::Primitive for VideoPrimitive {
    type Pipeline = VideoPipeline;

    fn prepare(
        &self,
        pipeline: &mut VideoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let Some((id, frame)) = &self.frame else { return };
        if !frame_is_valid(frame) {
            return;
        }
        let key = self.sink.id();
        let mut inst = pipeline.instances.remove(&key).unwrap_or_else(|| Instance {
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lumora-video-params"),
                size: PARAMS_SIZE,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            gpu: None,
            uploaded_id: 0,
            used: true,
        });
        inst.used = true;
        // (Re)create the textures only when the resolution changes.
        if inst.gpu.as_ref().is_none_or(|g| g.width != frame.width || g.height != frame.height) {
            inst.gpu = Some(pipeline.create_gpu(device, &inst.params, frame.width, frame.height));
            inst.uploaded_id = 0;
        }
        let gpu = inst.gpu.as_ref().expect("gpu resources exist");

        // Upload only frames we have not uploaded yet.
        if inst.uploaded_id != *id {
            write_plane(queue, &gpu.y_tex, &frame.y, frame.y_stride, frame.width, frame.height);
            write_plane(
                queue,
                &gpu.uv_tex,
                &frame.uv,
                frame.uv_stride,
                frame.width.div_ceil(2),
                frame.height.div_ceil(2),
            );
            inst.uploaded_id = *id;
            self.sink.mark_presented();
        }

        let scale = viewport.scale_factor();
        let (rect, crop) =
            layout_rects(frame.width as f32, frame.height as f32, bounds.width, bounds.height, &self.style);
        let (pw, ph) = (bounds.width * scale, bounds.height * scale);
        let flags = [
            if pipeline.srgb_target { 1.0f32 } else { 0.0 },
            self.style.radius * scale,
            if self.style.ambient { 1.0 } else { 0.0 },
            if self.style.black_outside { 1.0 } else { 0.0 },
        ];
        let size = [pw, ph, pw.min(ph) * self.style.inset.max(0.04) * 2.2, 0.0];
        let mut bytes = [0u8; PARAMS_SIZE as usize];
        for (i, v) in rect.iter().chain(crop.iter()).chain(flags.iter()).chain(size.iter()).enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        queue.write_buffer(&inst.params, 0, &bytes);
        pipeline.instances.insert(key, inst);
    }

    fn draw(&self, pipeline: &VideoPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if self.frame.as_ref().is_none_or(|(_, f)| !frame_is_valid(f)) {
            return true;
        }
        if let Some(gpu) = pipeline.instances.get(&self.sink.id()).and_then(|i| i.gpu.as_ref()) {
            pass.set_pipeline(&pipeline.pipeline);
            pass.set_bind_group(0, &gpu.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, ys: u32, uvs: u32) -> VideoFrame {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        VideoFrame {
            width: w,
            height: h,
            y: vec![0; (ys * (h - 1) + w) as usize],
            y_stride: ys,
            uv: vec![0; (uvs * (ch - 1) + cw * 2) as usize],
            uv_stride: uvs,
            pts_us: 0,
        }
    }

    #[test]
    fn validates_geometry() {
        assert!(frame_is_valid(&frame(1920, 1080, 1984, 1984)));
        assert!(frame_is_valid(&frame(3, 3, 3, 4))); // odd size: chroma is 2x2 texels
        let mut f = frame(16, 16, 16, 16);
        f.y.pop();
        assert!(!frame_is_valid(&f));
        let mut f = frame(16, 16, 16, 16);
        f.uv_stride = 8;
        assert!(!frame_is_valid(&f));
        let mut f = frame(16, 16, 16, 16);
        f.width = 0;
        assert!(!frame_is_valid(&f));
    }

    /// Same math as video.wgsl, for checking the constants.
    fn yuv_to_rgb(y: u8, u: u8, v: u8) -> [f32; 3] {
        let yy = (y as f32 / 255.0 - 16.0 / 255.0) * (255.0 / 219.0);
        let cb = (u as f32 / 255.0 - 128.0 / 255.0) * (255.0 / 224.0);
        let cr = (v as f32 / 255.0 - 128.0 / 255.0) * (255.0 / 224.0);
        [yy + 1.5748 * cr, yy - 0.1873 * cb - 0.4681 * cr, yy + 1.8556 * cb].map(|c| c.clamp(0.0, 1.0))
    }

    #[test]
    fn limited_range_endpoints() {
        assert!(yuv_to_rgb(16, 128, 128).iter().all(|c| c.abs() < 0.01)); // black
        assert!(yuv_to_rgb(235, 128, 128).iter().all(|c| (c - 1.0).abs() < 0.01)); // white
        let red = yuv_to_rgb(63, 102, 240);
        assert!(red[0] > 0.97 && red[1] < 0.03 && red[2] < 0.03, "{red:?}");
    }
}
