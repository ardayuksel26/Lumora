//! Cheap GPU placeholder for a person tile without camera: an animated
//! gradient in the person's color with a soft head+shoulders silhouette.
//! No textures and no per-frame CPU work besides one 48-byte uniform write.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

use iced::widget::shader::{self, Viewport};
use iced::wgpu;
use iced::{Color, Element, Event, Length, Rectangle, mouse, window};

/// A backdrop filling its parent. `key` identifies the tile (GPU state is per
/// key) and seeds the animation phase so tiles do not move in lockstep.
pub fn view<'a, M: 'a>(key: u64, color: Color, speaking: bool, radius: f32) -> Element<'a, M> {
    shader::Shader::new(Backdrop { key, color, speaking, radius }).width(Length::Fill).height(Length::Fill).into()
}

/// Animation phase offset in radians for a tile key.
pub fn phase_of(key: u64) -> f32 {
    (key % 6283) as f32 / 1000.0
}

/// Seconds of animation; slow flow (about 12 s per cycle).
fn clock() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32() * 0.5
}

struct Backdrop {
    key: u64,
    color: Color,
    speaking: bool,
    radius: f32,
}

/// Redraw period of the animation (about 15 Hz is plenty for a 12 s flow).
const FRAME: std::time::Duration = std::time::Duration::from_millis(66);

impl<M> shader::Program<M> for Backdrop {
    type State = ();
    type Primitive = Primitive;

    /// The animation is time-based (`clock()` is read in `draw`), so the widget only
    /// needs redraws: it schedules the next one itself on every `RedrawRequested`.
    /// No `Message` is produced, so `view()` is not rebuilt for the animation.
    fn update(&self, _: &mut (), event: &Event, _: Rectangle, _: mouse::Cursor) -> Option<shader::Action<M>> {
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => Some(shader::Action::request_redraw_at(*now + FRAME)),
            _ => None,
        }
    }

    fn draw(&self, _: &(), _: mouse::Cursor, _: Rectangle) -> Primitive {
        Primitive {
            key: self.key,
            color: [self.color.r, self.color.g, self.color.b, if self.speaking { 1.0 } else { 0.0 }],
            time: clock() + phase_of(self.key),
            radius: self.radius,
        }
    }
}

#[derive(Debug)]
struct Primitive {
    key: u64,
    color: [f32; 4],
    time: f32,
    radius: f32,
}

struct Instance {
    params: wgpu::Buffer,
    bind: wgpu::BindGroup,
    used: bool,
}

struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    srgb: bool,
    instances: HashMap<u64, Instance>,
}

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lumora-backdrop-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("backdrop.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lumora-backdrop-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lumora-backdrop-pl"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lumora-backdrop-pipeline"),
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
        Self { pipeline, layout, srgb: format.is_srgb(), instances: HashMap::new() }
    }

    fn trim(&mut self) {
        self.instances.retain(|_, i| std::mem::take(&mut i.used));
    }
}

impl shader::Primitive for Primitive {
    type Pipeline = Pipeline;

    fn prepare(
        &self,
        pipeline: &mut Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        if !pipeline.instances.contains_key(&self.key) {
            let params = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lumora-backdrop-params"),
                size: 48,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lumora-backdrop-bind"),
                layout: &pipeline.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() }],
            });
            pipeline.instances.insert(self.key, Instance { params, bind, used: true });
        }
        let srgb = pipeline.srgb;
        let inst = pipeline.instances.get_mut(&self.key).expect("instance exists");
        inst.used = true;
        let s = viewport.scale_factor();
        let vals: [f32; 12] = [
            self.color[0],
            self.color[1],
            self.color[2],
            self.color[3],
            self.time,
            bounds.width * s,
            bounds.height * s,
            self.radius * s,
            if srgb { 1.0 } else { 0.0 },
            0.0,
            0.0,
            0.0,
        ];
        let mut bytes = [0u8; 48];
        for (i, v) in vals.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        queue.write_buffer(&inst.params, 0, &bytes);
    }

    fn draw(&self, pipeline: &Pipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(inst) = pipeline.instances.get(&self.key) {
            pass.set_pipeline(&pipeline.pipeline);
            pass.set_bind_group(0, &inst.bind, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_differ_per_tile_and_stay_in_range() {
        assert!(phase_of(1) != phase_of(2000));
        assert!((0.0..6.3).contains(&phase_of(u64::MAX)));
    }
}
