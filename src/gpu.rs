use crate::paint::RgbaSprite;
use naga::back::wgsl as naga_wgsl;
use naga::front::glsl as naga_glsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};
use winit::window::Window;

pub const MAX_GL_DIM: usize = 1920;
pub const MAX_GL_BUFFERS: usize = 64;
pub const MAX_GL_VERTICES: usize = 32_768;
pub const MAX_GLSL_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_GLSL_BRACE_DEPTH: usize = 24;
pub const MAX_GPU_BUFFER_FLOATS: usize = 3072;
pub const MAX_GL_SHADERS: usize = 32;
pub const MAX_GL_PROGRAMS: usize = 16;

#[derive(Debug, Clone)]
pub struct GlShaderSlot {
    pub stage: naga::ShaderStage,
    pub source: String,
    pub compiled_wgsl: Option<String>,
    pub compile_log: String,
}

#[derive(Debug, Clone)]
pub struct GlProgramSlot {
    pub vs: Option<i32>,
    pub fs: Option<i32>,
    pub linked: bool,
    pub link_log: String,
}

/// Isolated headless wgpu device dedicated to WebGL offscreen verification (separate from compositor).
pub struct WebGlGpuDevice {
    pub device: wgpu::Device,
    pub _queue: wgpu::Queue,
}

impl WebGlGpuDevice {
    pub fn global() -> Option<&'static Self> {
        static GPU: OnceLock<Option<WebGlGpuDevice>> = OnceLock::new();
        GPU.get_or_init(Self::try_init).as_ref()
    }

    fn try_init() -> Option<Self> {
        if std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
            && cfg!(target_os = "linux")
        {
            return None;
        }
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY | wgpu::Backends::GL,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("nihility-webgl-isolated-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            },
            None,
        ))
        .ok()?;
        device.on_uncaptured_error(Box::new(|_err| {}));
        Some(Self {
            device,
            _queue: queue,
        })
    }

    pub fn validate_wgsl_module(&self, wgsl: &str) -> Result<(), String> {
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let _module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nihility-webgl-shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        if let Some(err) = pollster::block_on(self.device.pop_error_scope()) {
            return Err(format!("WebGL GPU out of memory: {err}"));
        }
        if let Some(err) = pollster::block_on(self.device.pop_error_scope()) {
            return Err(format!("WebGL GPU validation error: {err}"));
        }
        Ok(())
    }
}

fn check_glsl_static_bounds(src: &str) -> Result<(), String> {
    if src.is_empty() || src.len() > MAX_GLSL_SOURCE_BYTES {
        return Err("GLSL source empty or exceeds 64 KiB cap".to_string());
    }
    let mut depth = 0i32;
    let mut max_depth = 0i32;
    for ch in src.bytes() {
        if ch == b'{' {
            depth += 1;
            max_depth = max_depth.max(depth);
        } else if ch == b'}' {
            depth -= 1;
        }
    }
    if max_depth as usize > MAX_GLSL_BRACE_DEPTH || depth != 0 {
        return Err("GLSL nesting depth exceeds cap or unbalanced braces".to_string());
    }
    let loop_kw = src.matches("for").count() + src.matches("while").count();
    if loop_kw > 16 || src.matches("#define").count() > 32 {
        return Err("GLSL loop or macro count exceeds safety bound".to_string());
    }
    Ok(())
}

/// Normalize WebGL 1.0 / ES 3.00 source into Vulkan/desktop `#version 450` compatible with Naga.
pub fn normalize_webgl_glsl(src: &str, stage: naga::ShaderStage) -> String {
    let mut body = String::with_capacity(src.len() + 128);
    let mut uniform_fields = Vec::new();
    let mut sampler_decls = Vec::new();
    let mut in_loc = 0u32;
    let mut out_loc = 0u32;
    let mut sampler_binding = 1u32;
    let mut uses_frag_color = false;
    let mut declared_frag_out = false;

    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("#version ") || trimmed.starts_with("precision ") {
            continue;
        }
        if stage == naga::ShaderStage::Fragment && trimmed.contains("out vec4") {
            declared_frag_out = true;
        }
        if trimmed.contains("gl_FragColor") {
            uses_frag_color = true;
        }
        if trimmed.starts_with("uniform ") && !trimmed.contains('{') {
            let rest = trimmed.trim_start_matches("uniform ").trim();
            if rest.starts_with("sampler") {
                sampler_decls.push(format!(
                    "layout(set = 0, binding = {sampler_binding}) uniform {rest}"
                ));
                sampler_binding += 1;
            } else {
                uniform_fields.push(rest.to_string());
            }
            continue;
        }
        let mut line = raw_line.to_string();
        if trimmed.starts_with("attribute ") {
            let rest = trimmed.trim_start_matches("attribute ").trim();
            line = format!("layout(location = {in_loc}) in {rest}");
            in_loc += 1;
        } else if trimmed.starts_with("varying ") {
            let rest = trimmed.trim_start_matches("varying ").trim();
            let qual = if stage == naga::ShaderStage::Vertex {
                let l = format!("layout(location = {out_loc}) out {rest}");
                out_loc += 1;
                l
            } else {
                let l = format!("layout(location = {in_loc}) in {rest}");
                in_loc += 1;
                l
            };
            line = qual;
        } else if trimmed.starts_with("in ") && !trimmed.contains("layout(") {
            line = format!("layout(location = {in_loc}) {trimmed}");
            in_loc += 1;
        } else if trimmed.starts_with("out ") && !trimmed.contains("layout(") {
            line = format!("layout(location = {out_loc}) {trimmed}");
            out_loc += 1;
        }
        line = line.replace("texture2D(", "texture(");
        line = line.replace("gl_FragColor", "_nih_frag_color");
        body.push_str(&line);
        body.push('\n');
    }

    let mut out = String::from("#version 450\n");
    if !uniform_fields.is_empty() {
        out.push_str("layout(set = 0, binding = 0) uniform _NihWebGlUniforms {\n");
        for f in &uniform_fields {
            out.push_str("    ");
            out.push_str(f);
            out.push('\n');
        }
        out.push_str("};\n");
    }
    for s in &sampler_decls {
        out.push_str(s);
        out.push('\n');
    }
    if stage == naga::ShaderStage::Fragment && uses_frag_color && !declared_frag_out {
        out.push_str("layout(location = 0) out vec4 _nih_frag_color;\n");
    }
    out.push_str(&body);
    out
}

/// Compile and validate WebGL GLSL ES source via `naga`, returning validated WGSL.
pub fn compile_and_validate_glsl_es(
    source: &str,
    stage: naga::ShaderStage,
) -> Result<String, String> {
    check_glsl_static_bounds(source)?;
    let normalized = normalize_webgl_glsl(source, stage);
    let mut frontend = naga_glsl::Frontend::default();
    let module = frontend
        .parse(&naga_glsl::Options::from(stage), &normalized)
        .map_err(|errs| format!("GLSL parse error: {errs:?}"))?;
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::empty());
    let info = validator
        .validate(&module)
        .map_err(|e| format!("GLSL validation error: {e}"))?;
    let wgsl = naga_wgsl::write_string(&module, &info, naga_wgsl::WriterFlags::empty())
        .map_err(|e| format!("WGSL emit error: {e}"))?;
    if let Some(gpu) = WebGlGpuDevice::global() {
        gpu.validate_wgsl_module(&wgsl)?;
    }
    Ok(wgsl)
}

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
    pub uniform_mat4: [f32; 16],
    pub stride_floats: usize,
    pub depth_test: bool,
    pub origin_clean: bool,
    pub buffers: HashMap<i32, Vec<f32>>,
    pub bound_buffer: Option<i32>,
    next_buf_id: i32,
    pub shaders: HashMap<i32, GlShaderSlot>,
    next_shader_id: i32,
    pub programs: HashMap<i32, GlProgramSlot>,
    next_program_id: i32,
    pub active_program: Option<i32>,
    pub textures: HashMap<i32, (u32, u32, Vec<u8>)>,
    next_tex_id: i32,
    pub depth_buffer: Vec<f32>,
    pub rgba: Vec<u8>,
}

impl WebGlContextState {
    pub fn program_info_log(&self, prog_id: i32) -> &str {
        self.programs
            .get(&prog_id)
            .map(|p| p.link_log.as_str())
            .unwrap_or("")
    }

    pub fn shader_info_log(&self, shader_id: i32) -> &str {
        self.shaders
            .get(&shader_id)
            .map(|s| s.compile_log.as_str())
            .unwrap_or("")
    }

    pub fn new(width: usize, height: usize) -> Self {
        let w = width.clamp(1, MAX_GL_DIM);
        let h = height.clamp(1, MAX_GL_DIM);
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        Self {
            width: w,
            height: h,
            clear_rgba: [0, 0, 0, 255],
            uniform_rgba: [159, 140, 255, 255],
            uniform_mat4: [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ],
            stride_floats: 2,
            depth_test: false,
            origin_clean: true,
            buffers: HashMap::new(),
            bound_buffer: None,
            next_buf_id: 1,
            shaders: HashMap::new(),
            next_shader_id: 1,
            programs: HashMap::new(),
            next_program_id: 1,
            active_program: None,
            textures: HashMap::new(),
            next_tex_id: 1,
            depth_buffer: vec![1.0; w * h],
            rgba,
        }
    }

    pub fn create_shader(&mut self, gl_type: i32) -> i32 {
        if self.shaders.len() >= MAX_GL_SHADERS {
            return -1;
        }
        let stage = if gl_type == 35633 {
            naga::ShaderStage::Vertex
        } else {
            naga::ShaderStage::Fragment
        };
        let id = self.next_shader_id;
        self.next_shader_id += 1;
        self.shaders.insert(
            id,
            GlShaderSlot {
                stage,
                source: String::new(),
                compiled_wgsl: None,
                compile_log: String::new(),
            },
        );
        id
    }

    pub fn shader_source(&mut self, shader_id: i32, src: String) {
        if let Some(sh) = self.shaders.get_mut(&shader_id) {
            sh.source = src;
            sh.compiled_wgsl = None;
            sh.compile_log.clear();
        }
    }

    pub fn compile_shader(&mut self, shader_id: i32) -> bool {
        let Some(sh) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        match compile_and_validate_glsl_es(&sh.source, sh.stage) {
            Ok(wgsl) => {
                sh.compiled_wgsl = Some(wgsl);
                sh.compile_log.clear();
                true
            }
            Err(err) => {
                sh.compiled_wgsl = None;
                sh.compile_log = err;
                false
            }
        }
    }

    pub fn create_program(&mut self) -> i32 {
        if self.programs.len() >= MAX_GL_PROGRAMS {
            return -1;
        }
        let id = self.next_program_id;
        self.next_program_id += 1;
        self.programs.insert(
            id,
            GlProgramSlot {
                vs: None,
                fs: None,
                linked: false,
                link_log: String::new(),
            },
        );
        id
    }

    pub fn attach_shader(&mut self, prog_id: i32, shader_id: i32) {
        let Some(stage) = self.shaders.get(&shader_id).map(|s| s.stage) else {
            return;
        };
        if let Some(prog) = self.programs.get_mut(&prog_id) {
            if stage == naga::ShaderStage::Vertex {
                prog.vs = Some(shader_id);
            } else {
                prog.fs = Some(shader_id);
            }
        }
    }

    pub fn link_program(&mut self, prog_id: i32) -> bool {
        let Some(prog) = self.programs.get(&prog_id).cloned() else {
            return false;
        };
        let vs_ok = prog
            .vs
            .and_then(|id| self.shaders.get(&id))
            .is_some_and(|s| s.compiled_wgsl.is_some());
        let fs_ok = prog
            .fs
            .and_then(|id| self.shaders.get(&id))
            .is_some_and(|s| s.compiled_wgsl.is_some());
        if let Some(p) = self.programs.get_mut(&prog_id) {
            p.linked = vs_ok && fs_ok;
            if !p.linked {
                p.link_log = "Missing compiled vertex or fragment shader".to_string();
            }
            return p.linked;
        }
        false
    }

    pub fn create_texture(&mut self) -> i32 {
        if self.textures.len() >= 32 {
            return -1;
        }
        let id = self.next_tex_id;
        self.next_tex_id += 1;
        self.textures.insert(id, (0, 0, Vec::new()));
        id
    }

    pub fn upload_texture(&mut self, tex_id: i32, sprite: &RgbaSprite, taint: bool) {
        if taint {
            self.origin_clean = false;
        }
        if let Some(slot) = self.textures.get_mut(&tex_id) {
            *slot = (sprite.width as u32, sprite.height as u32, sprite.rgba.clone());
        }
    }

    pub fn set_uniform_mat4(&mut self, m: &[f32]) {
        if m.len() >= 16 {
            self.uniform_mat4.copy_from_slice(&m[..16]);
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
        for px in self.rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&c);
        }
        self.depth_buffer.fill(1.0);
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
        let w = self.width;
        let h = self.height;
        let m = self.uniform_mat4;
        if let Some(pid) = self.active_program {
            if !self.programs.get(&pid).is_some_and(|p| p.linked) {
                return;
            }
        }
        let transform_xy = |x: f32, y: f32, z: f32| -> (f32, f32, f32) {
            let nx = m[0] * x + m[4] * y + m[8] * z + m[12];
            let ny = m[1] * x + m[5] * y + m[9] * z + m[13];
            let nz = m[2] * x + m[6] * y + m[10] * z + m[14];
            let nw = (m[3] * x + m[7] * y + m[11] * z + m[15]).max(1e-5);
            let (px, py) = to_px(nx / nw, ny / nw, w, h);
            (px, py, (nz / nw + 1.0) * 0.5)
        };
        let depth_opt = self.depth_test.then_some(&mut self.depth_buffer[..]);
        let col = self.uniform_rgba;
        match mode {
            // TRIANGLES (4) or TRIANGLE_STRIP (5)
            4 | 5 => {
                let step = if mode == 4 { 3 } else { 1 };
                let mut i = first;
                let mut tris_drawn = 0usize;
                let mut depth_slice = depth_opt;
                while i + 2 < vert_count && tris_drawn < 512 {
                    tris_drawn += 1;
                    let i0 = i * stride;
                    let i1 = (i + 1) * stride;
                    let i2 = (i + 2) * stride;
                    let z0 = if stride >= 3 { data[i0 + 2] } else { 0.0 };
                    let z1 = if stride >= 3 { data[i1 + 2] } else { 0.0 };
                    let z2 = if stride >= 3 { data[i2 + 2] } else { 0.0 };
                    let p0 = transform_xy(data[i0], data[i0 + 1], z0);
                    let p1 = transform_xy(data[i1], data[i1 + 1], z1);
                    let p2 = transform_xy(data[i2], data[i2 + 1], z2);
                    let avg_z = (p0.2 + p1.2 + p2.2) / 3.0;
                    rasterize_triangle_rgba_depth(
                        &mut self.rgba,
                        depth_slice.as_deref_mut(),
                        w,
                        h,
                        [(p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1)],
                        avg_z,
                        col,
                    );
                    i += step;
                }
            }
            // POINTS (0)
            0 => {
                for i in first..vert_count {
                    let base = i * stride;
                    let z = if stride >= 3 { data[base + 2] } else { 0.0 };
                    let (px, py, _) = transform_xy(data[base], data[base + 1], z);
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

fn rasterize_triangle_rgba_depth(
    rgba: &mut [u8],
    mut depth_buf: Option<&mut [f32]>,
    w: usize,
    h: usize,
    pts: [(f32, f32); 3],
    depth: f32,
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
                if let Some(ref mut db) = depth_buf {
                    let idx = (py as usize) * w + (px as usize);
                    if idx < db.len() {
                        if depth > db[idx] {
                            continue;
                        }
                        db[idx] = depth;
                    }
                }
                plot_pixel(rgba, w, h, px, py, col);
            }
        }
    }
}

/// Compile and validate a WGSL shader module for WebGPU using `naga::front::wgsl` + strict bounds.
pub fn validate_wgsl_shader(src: &str) -> Result<String, String> {
    if src.len() > MAX_GLSL_SHADER_BYTES {
        return Err("WGSL shader exceeds 64 KiB cap".to_string());
    }
    let mut brace_depth = 0usize;
    let mut max_depth = 0usize;
    for ch in src.chars() {
        if ch == '{' {
            brace_depth += 1;
            max_depth = max_depth.max(brace_depth);
        } else if ch == '}' {
            brace_depth = brace_depth.saturating_sub(1);
        }
    }
    if max_depth > MAX_GLSL_BRACE_DEPTH {
        return Err("WGSL shader exceeds maximum nesting depth (24)".to_string());
    }
    let module = naga::front::wgsl::parse_str(src)
        .map_err(|e| format!("WGSL parse error: {}", e.emit_to_string(src)))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator
        .validate(&module)
        .map_err(|e| format!("WGSL validation error: {e:?}"))?;
    Ok("validated".to_string())
}

#[derive(Debug, Clone)]
pub struct WebGpuShader {
    pub valid: bool,
    pub log: String,
}

#[derive(Debug, Clone)]
pub struct WebGpuPipeline {
    pub vertex_shader: i32,
    pub fragment_shader: i32,
}

#[derive(Debug, Clone)]
pub struct WebGpuState {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub shaders: HashMap<i32, WebGpuShader>,
    pub pipelines: HashMap<i32, WebGpuPipeline>,
    pub buffers: HashMap<i32, Vec<f32>>,
    pub next_id: i32,
    pub clear_rgba: [f32; 4],
}

impl WebGpuState {
    pub fn new(width: usize, height: usize) -> Self {
        let w = width.clamp(1, MAX_GL_DIM);
        let h = height.clamp(1, MAX_GL_DIM);
        Self {
            width: w,
            height: h,
            rgba: vec![0; w * h * 4],
            shaders: HashMap::new(),
            pipelines: HashMap::new(),
            buffers: HashMap::new(),
            next_id: 1,
            clear_rgba: [0.0, 0.0, 0.0, 1.0],
        }
    }

    pub fn create_shader_module(&mut self, code: &str) -> (i32, String) {
        let id = self.next_id;
        self.next_id += 1;
        match validate_wgsl_shader(code) {
            Ok(_) => {
                self.shaders.insert(
                    id,
                    WebGpuShader {
                        valid: true,
                        log: String::new(),
                    },
                );
                (id, String::new())
            }
            Err(err) => {
                self.shaders.insert(
                    id,
                    WebGpuShader {
                        valid: false,
                        log: err.clone(),
                    },
                );
                (id, err)
            }
        }
    }

    pub fn create_buffer(&mut self, data: Vec<f32>) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        let capped = data.into_iter().take(MAX_GL_VERTICES * 6).collect();
        self.buffers.insert(id, capped);
        id
    }

    pub fn create_render_pipeline(&mut self, vs_id: i32, fs_id: i32) -> i32 {
        let id = self.next_id;
        self.next_id += 1;
        self.pipelines.insert(
            id,
            WebGpuPipeline {
                vertex_shader: vs_id,
                fragment_shader: fs_id,
            },
        );
        id
    }

    pub fn execute_pass(
        &mut self,
        clear_rgba: [f32; 4],
        pipeline_id: i32,
        buffer_id: i32,
        vertex_count: usize,
        tint: [f32; 4],
    ) {
        self.clear_rgba = clear_rgba;
        let cr = (clear_rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cg = (clear_rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cb = (clear_rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        let ca = (clear_rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        for px in self.rgba.chunks_exact_mut(4) {
            px[0] = cr;
            px[1] = cg;
            px[2] = cb;
            px[3] = ca;
        }
        let pipeline_ok = self.pipelines.get(&pipeline_id).is_some_and(|p| {
            self.shaders.get(&p.vertex_shader).is_some_and(|s| s.valid)
                && self.shaders.get(&p.fragment_shader).is_some_and(|s| s.valid)
        });
        if !pipeline_ok {
            return;
        }
        if let Some(verts) = self.buffers.get(&buffer_id) {
            let max_v = (verts.len() / 2).min(vertex_count).min(512 * 3);
            let tris = max_v / 3;
            let col = [
                (tint[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ];
            for t in 0..tris {
                let b = t * 6;
                if b + 5 >= verts.len() {
                    break;
                }
                let mut pts = [(0.0f32, 0.0f32); 3];
                for i in 0..3 {
                    let nx = verts[b + i * 2];
                    let ny = verts[b + i * 2 + 1];
                    pts[i] = (
                        ((nx + 1.0) * 0.5) * self.width as f32,
                        ((1.0 - ny) * 0.5) * self.height as f32,
                    );
                }
                rasterize_triangle_rgba_depth(&mut self.rgba, None, self.width, self.height, pts, 0.0, col);
            }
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

/// Compile and validate a WGSL shader module for WebGPU using `naga::front::wgsl` + strict bounds.
pub fn validate_wgsl_shader(src: &str) -> Result<(bool, bool), String> {
    if src.len() > MAX_GLSL_SOURCE_BYTES {
        return Err("WGSL shader exceeds 64 KiB cap".to_string());
    }
    let mut brace_depth = 0usize;
    let mut max_depth = 0usize;
    for ch in src.chars() {
        if ch == '{' {
            brace_depth += 1;
            max_depth = max_depth.max(brace_depth);
        } else if ch == '}' {
            brace_depth = brace_depth.saturating_sub(1);
        }
    }
    if max_depth > MAX_GLSL_BRACE_DEPTH || brace_depth != 0 {
        return Err("WGSL shader exceeds maximum nesting depth (24) or has unbalanced braces".to_string());
    }
    let module = naga::front::wgsl::parse_str(src)
        .map_err(|e| format!("WGSL parse error: {}", e.emit_to_string(src)))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator
        .validate(&module)
        .map_err(|e| format!("WGSL validation error: {e:?}"))?;
    let has_vs = module
        .entry_points
        .iter()
        .any(|ep| ep.stage == naga::ShaderStage::Vertex);
    let has_fs = module
        .entry_points
        .iter()
        .any(|ep| ep.stage == naga::ShaderStage::Fragment);
    Ok((has_vs, has_fs))
}

#[derive(Debug, Clone)]
pub struct WebGpuShader {
    pub valid: bool,
    pub has_vertex: bool,
    pub has_fragment: bool,
}

#[derive(Debug, Clone)]
pub struct WebGpuPipeline {
    pub vertex_shader: i32,
    pub fragment_shader: i32,
}

#[derive(Debug, Clone)]
pub struct WebGpuState {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub shaders: HashMap<i32, WebGpuShader>,
    pub pipelines: HashMap<i32, WebGpuPipeline>,
    pub buffers: HashMap<i32, Vec<f32>>,
    pub next_id: i32,
}

impl WebGpuState {
    pub fn new(width: usize, height: usize) -> Self {
        let w = width.clamp(1, MAX_GL_DIM);
        let h = height.clamp(1, 1080);
        Self {
            width: w,
            height: h,
            rgba: vec![0; w * h * 4],
            shaders: HashMap::new(),
            pipelines: HashMap::new(),
            buffers: HashMap::new(),
            next_id: 1,
        }
    }

    pub fn create_shader_module(&mut self, code: &str) -> (i32, String) {
        if self.shaders.len() >= MAX_GL_SHADERS {
            self.shaders.clear();
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        match validate_wgsl_shader(code) {
            Ok((has_vertex, has_fragment)) => {
                self.shaders.insert(
                    id,
                    WebGpuShader {
                        valid: true,
                        has_vertex,
                        has_fragment,
                    },
                );
                (id, String::new())
            }
            Err(err) => {
                self.shaders.insert(
                    id,
                    WebGpuShader {
                        valid: false,
                        has_vertex: false,
                        has_fragment: false,
                    },
                );
                (id, err)
            }
        }
    }

    pub fn create_buffer(&mut self, data: Vec<f32>) -> i32 {
        if self.buffers.len() >= MAX_GL_BUFFERS {
            self.buffers.clear();
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let capped = data.into_iter().take(MAX_GPU_BUFFER_FLOATS).collect();
        self.buffers.insert(id, capped);
        id
    }

    pub fn create_render_pipeline(&mut self, vs_id: i32, fs_id: i32) -> Result<i32, String> {
        let vs_ok = self
            .shaders
            .get(&vs_id)
            .is_some_and(|s| s.valid && s.has_vertex);
        let fs_ok = self
            .shaders
            .get(&fs_id)
            .is_some_and(|s| s.valid && s.has_fragment);
        if !vs_ok || !fs_ok {
            return Err("WebGPU render pipeline requires valid @vertex and @fragment shaders".to_string());
        }
        if self.pipelines.len() >= MAX_GL_PROGRAMS {
            self.pipelines.clear();
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.pipelines.insert(
            id,
            WebGpuPipeline {
                vertex_shader: vs_id,
                fragment_shader: fs_id,
            },
        );
        Ok(id)
    }

    pub fn execute_pass(
        &mut self,
        clear_rgba: [f32; 4],
        pipeline_id: i32,
        buffer_id: i32,
        vertex_count: usize,
        tint: [f32; 4],
    ) {
        let cr = (clear_rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cg = (clear_rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cb = (clear_rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        let ca = (clear_rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        for px in self.rgba.chunks_exact_mut(4) {
            px[0] = cr;
            px[1] = cg;
            px[2] = cb;
            px[3] = ca;
        }
        let pipeline_ok = self.pipelines.get(&pipeline_id).is_some_and(|p| {
            self.shaders.get(&p.vertex_shader).is_some_and(|s| s.valid && s.has_vertex)
                && self.shaders.get(&p.fragment_shader).is_some_and(|s| s.valid && s.has_fragment)
        });
        if !pipeline_ok {
            return;
        }
        if let Some(verts) = self.buffers.get(&buffer_id) {
            let max_v = (verts.len() / 2).min(vertex_count).min(512 * 3);
            let tris = max_v / 3;
            let col = [
                (tint[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                (tint[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ];
            for t in 0..tris {
                let b = t * 6;
                if b + 5 >= verts.len() {
                    break;
                }
                let mut pts = [(0.0f32, 0.0f32); 3];
                let mut valid = true;
                for i in 0..3 {
                    let nx = verts[b + i * 2];
                    let ny = verts[b + i * 2 + 1];
                    if !nx.is_finite() || !ny.is_finite() {
                        valid = false;
                        break;
                    }
                    pts[i] = (
                        ((nx + 1.0) * 0.5) * self.width as f32,
                        ((1.0 - ny) * 0.5) * self.height as f32,
                    );
                }
                if valid {
                    rasterize_triangle_rgba_depth(&mut self.rgba, None, self.width, self.height, pts, 0.0, col);
                }
            }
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

    #[test]
    fn naga_compiles_valid_webgl_glsl_to_wgsl_and_rejects_bombs() {
        let vs = r#"
attribute vec2 a_pos;
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        let fs = r#"
precision mediump float;
uniform vec4 u_color;
void main() {
    gl_FragColor = vec4(1.0, 0.2, 0.8, 1.0);
}
"#;
        let mut gl = WebGlContextState::new(32, 32);
        let vs_id = gl.create_shader(35633);
        let fs_id = gl.create_shader(35632);
        gl.shader_source(vs_id, vs.to_string());
        gl.shader_source(fs_id, fs.to_string());
        assert!(gl.compile_shader(vs_id), "vs compile: {}", gl.shaders[&vs_id].compile_log);
        assert!(gl.compile_shader(fs_id), "fs compile: {}", gl.shaders[&fs_id].compile_log);
        let prog = gl.create_program();
        gl.attach_shader(prog, vs_id);
        gl.attach_shader(prog, fs_id);
        assert!(gl.link_program(prog));

        let bad_loop = "void main() { ".to_string() + &"for(int i=0;i<1;i++){}".repeat(20) + " }";
        assert!(compile_and_validate_glsl_es(&bad_loop, naga::ShaderStage::Fragment).is_err());
    }
}
