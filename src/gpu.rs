use crate::paint::RgbaSprite;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use wgpu::util::DeviceExt;
use winit::window::Window;

pub const MAX_GL_DIM: usize = 1920;
pub const MAX_GL_BUFFERS: usize = 64;
pub const MAX_GL_VERTICES: usize = 32_768;

const BLIT_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var out: VsOut;
    let x = f32((idx << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(idx & 2u) * 2.0;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(f32((idx << 1u) & 2u) * 0.5, f32(idx & 2u) * 0.5);
    return out;
}

@group(0) @binding(0) var frame_tex: texture_2d<f32>;
@group(0) @binding(1) var frame_samp: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(frame_tex, frame_samp, in.uv);
}
"#;

pub fn xrgb_u32_to_rgba_bytes(pixels: &[u32], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(pixels.len() * 4);
    for &px in pixels {
        out.push(((px >> 16) & 0xFF) as u8);
        out.push(((px >> 8) & 0xFF) as u8);
        out.push((px & 0xFF) as u8);
        out.push(255);
    }
}

pub struct WgpuPresenter {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    tex_size: (u32, u32),
    texture: Option<wgpu::Texture>,
    bind_group: Option<wgpu::BindGroup>,
    rgba_staging: Vec<u8>,
}

impl WgpuPresenter {
    pub fn try_new(window: Arc<Window>, width: u32, height: u32) -> Option<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY | wgpu::Backends::GL,
            ..Default::default()
        });
        let surface = instance.create_surface(Arc::clone(&window)).ok()?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .or_else(|| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: true,
            }))
        })?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("nihility-wgpu-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            },
            None,
        ))
        .ok()?;
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                *f == wgpu::TextureFormat::Bgra8UnormSrgb
                    || *f == wgpu::TextureFormat::Rgba8UnormSrgb
            })
            .or_else(|| caps.formats.first().copied())?;
        let alpha_mode = caps.alpha_modes.first().copied()?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nihility-blit-shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nihility-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("nihility-blit-pl"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("nihility-blit-pipe"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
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
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        Some(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group_layout,
            sampler,
            tex_size: (0, 0),
            texture: None,
            bind_group: None,
            rgba_staging: Vec::new(),
        })
    }

    pub fn present_xrgb(&mut self, pixels: &[u32], width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.config.width != w || self.config.height != h {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&self.device, &self.config);
        }
        if self.tex_size != (w, h) || self.texture.is_none() {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("nihility-frame-tex"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("nihility-frame-bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.tex_size = (w, h);
            self.texture = Some(tex);
            self.bind_group = Some(bg);
        }
        xrgb_u32_to_rgba_bytes(pixels, &mut self.rgba_staging);
        if let Some(tex) = &self.texture {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &self.rgba_staging,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * w),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(_) => {
                self.surface.configure(&self.device, &self.config);
                match self.surface.get_current_texture() {
                    Ok(f) => f,
                    Err(_) => return,
                }
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("nihility-present-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nihility-present-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            if let Some(bg) = &self.bind_group {
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
    }
}

enum CompositorBackend {
    Wgpu(Box<WgpuPresenter>),
    Softbuffer {
        _context: softbuffer::Context<Arc<Window>>,
        surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    },
}

pub struct CompositorSurface {
    backend: CompositorBackend,
    cpu_pixels: Vec<u32>,
}

impl CompositorSurface {
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        if let Some(gpu) = WgpuPresenter::try_new(Arc::clone(&window), size.width, size.height) {
            return Ok(Self {
                backend: CompositorBackend::Wgpu(Box::new(gpu)),
                cpu_pixels: Vec::new(),
            });
        }
        let context = softbuffer::Context::new(Arc::clone(&window))
            .map_err(|e| format!("softbuffer context init failed: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window)
            .map_err(|e| format!("softbuffer surface init failed: {e}"))?;
        Ok(Self {
            backend: CompositorBackend::Softbuffer {
                _context: context,
                surface,
            },
            cpu_pixels: Vec::new(),
        })
    }

    pub fn render_and_present<F>(&mut self, width: u32, height: u32, draw: F)
    where
        F: FnOnce(&mut [u32]),
    {
        let (Some(nw), Some(nh)) = (NonZeroU32::new(width), NonZeroU32::new(height)) else {
            return;
        };
        match &mut self.backend {
            CompositorBackend::Wgpu(gpu) => {
                let len = (width as usize).saturating_mul(height as usize);
                if self.cpu_pixels.len() != len {
                    self.cpu_pixels.resize(len, 0);
                }
                draw(&mut self.cpu_pixels);
                gpu.present_xrgb(&self.cpu_pixels, width, height);
            }
            CompositorBackend::Softbuffer { surface, .. } => {
                if surface.resize(nw, nh).is_err() {
                    return;
                }
                if let Ok(mut buffer) = surface.buffer_mut() {
                    draw(&mut buffer);
                    let _ = buffer.present();
                }
            }
        }
    }
}

pub struct WebGlContextState {
    pub width: usize,
    pub height: usize,
    pub clear_rgba: [u8; 4],
    pub uniform_rgba: [u8; 4],
    pub stride_floats: usize,
    pub buffers: HashMap<i32, Vec<f32>>,
    pub bound_buffer: Option<i32>,
    next_buf_id: i32,
    pub rgba: Vec<u8>,
}

impl WebGlContextState {
    pub fn new(width: usize, height: usize) -> Self {
        let w = width.clamp(1, MAX_GL_DIM);
        let h = height.clamp(1, MAX_GL_DIM);
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        Self {
            width: w,
            height: h,
            clear_rgba: [0, 0, 0, 255],
            uniform_rgba: [159, 140, 255, 255],
            stride_floats: 2,
            buffers: HashMap::new(),
            bound_buffer: None,
            next_buf_id: 1,
            rgba,
        }
    }

    pub fn set_clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_rgba = [
            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
    }

    pub fn set_uniform_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.uniform_rgba = [
            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
    }

    pub fn clear(&mut self) {
        let c = self.clear_rgba;
        for px in self.rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&c);
        }
    }

    pub fn create_buffer(&mut self) -> i32 {
        if self.buffers.len() >= MAX_GL_BUFFERS {
            return -1;
        }
        let id = self.next_buf_id;
        self.next_buf_id += 1;
        self.buffers.insert(id, Vec::new());
        id
    }

    pub fn upload_bound_data(&mut self, floats: Vec<f32>) {
        if let Some(id) = self.bound_buffer {
            if let Some(buf) = self.buffers.get_mut(&id) {
                let capped_len = floats.len().min(MAX_GL_VERTICES * 6);
                *buf = floats[..capped_len].to_vec();
            }
        }
    }

    pub fn draw_arrays(&mut self, mode: i32, first: usize, count: usize) {
        let Some(bid) = self.bound_buffer else {
            return;
        };
        let Some(data) = self.buffers.get(&bid).cloned() else {
            return;
        };
        let stride = self.stride_floats.clamp(2, 6);
        let vert_count = (data.len() / stride).min(first.saturating_add(count));
        if first >= vert_count {
            return;
        }
        let to_px = |ndc_x: f32, ndc_y: f32, w: usize, h: usize| -> (f32, f32) {
            let px = ((ndc_x + 1.0) * 0.5) * (w as f32);
            let py = ((1.0 - ndc_y) * 0.5) * (h as f32);
            (px, py)
        };
        let col = self.uniform_rgba;
        let w = self.width;
        let h = self.height;
        match mode {
            // TRIANGLES (4) or TRIANGLE_STRIP (5)
            4 | 5 => {
                let step = if mode == 4 { 3 } else { 1 };
                let mut i = first;
                while i + 2 < vert_count {
                    let i0 = i * stride;
                    let i1 = (i + 1) * stride;
                    let i2 = (i + 2) * stride;
                    let p0 = to_px(data[i0], data[i0 + 1], w, h);
                    let p1 = to_px(data[i1], data[i1 + 1], w, h);
                    let p2 = to_px(data[i2], data[i2 + 1], w, h);
                    rasterize_triangle_rgba(&mut self.rgba, w, h, [p0, p1, p2], col);
                    i += step;
                }
            }
            // POINTS (0)
            0 => {
                for i in first..vert_count {
                    let (px, py) = to_px(data[i * stride], data[i * stride + 1], w, h);
                    plot_pixel(&mut self.rgba, w, h, px.round() as i32, py.round() as i32, col);
                }
            }
            _ => {}
        }
    }

    pub fn to_sprite(&self) -> RgbaSprite {
        RgbaSprite {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
        }
    }
}

fn plot_pixel(rgba: &mut [u8], w: usize, h: usize, x: i32, y: i32, col: [u8; 4]) {
    if x < 0 || y < 0 || (x as usize) >= w || (y as usize) >= h {
        return;
    }
    let idx = ((y as usize) * w + (x as usize)) * 4;
    rgba[idx..idx + 4].copy_from_slice(&col);
}

fn edge_fn(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> f32 {
    (p.0 - a.0) * (b.1 - a.1) - (p.1 - a.1) * (b.0 - a.0)
}

fn rasterize_triangle_rgba(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    pts: [(f32, f32); 3],
    col: [u8; 4],
) {
    let [p0, p1, p2] = pts;
    let area = edge_fn(p0, p1, p2);
    if area.abs() < 1e-4 {
        return;
    }
    let sign = if area > 0.0 { 1.0 } else { -1.0 };
    let min_x = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(0);
    let min_y = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(0);
    let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(w as i32 - 1);
    let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(h as i32 - 1);
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let sample = (px as f32 + 0.5, py as f32 + 0.5);
            if edge_fn(p0, p1, sample) * sign >= -0.001
                && edge_fn(p1, p2, sample) * sign >= -0.001
                && edge_fn(p2, p0, sample) * sign >= -0.001
            {
                plot_pixel(rgba, w, h, px, py, col);
            }
        }
    }
}

pub fn create_identity_uniform_buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("nihility-gl-uniform"),
        contents: &[0u8; 16],
        usage: wgpu::BufferUsages::UNIFORM,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swizzles_xrgb_u32_to_rgba_bytes() {
        let mut out = Vec::new();
        xrgb_u32_to_rgba_bytes(&[0x0012_3456, 0x00FF_00AA], &mut out);
        assert_eq!(out, vec![0x12, 0x34, 0x56, 255, 0xFF, 0x00, 0xAA, 255]);
    }

    #[test]
    fn rasterizes_webgl_clear_and_ndc_triangle() {
        let mut gl = WebGlContextState::new(40, 40);
        gl.set_clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear();
        let buf = gl.create_buffer();
        gl.bound_buffer = Some(buf);
        gl.upload_bound_data(vec![-0.5, -0.5, 0.5, -0.5, 0.0, 0.5]);
        gl.set_uniform_color(0.6, 0.2, 1.0, 1.0);
        gl.draw_arrays(4, 0, 3);
        let corner = &gl.rgba[0..4];
        assert_eq!(corner, &[0, 0, 0, 255]);
        let center_idx = (20 * 40 + 20) * 4;
        assert!(gl.rgba[center_idx + 2] > 200, "expected purple pixel at center");
    }
}
