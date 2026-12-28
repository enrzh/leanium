//! An experiment: tiles as textures, put together by the GPU.
//!
//! Only with the cargo feature `gpu` and `--compositor gpu`. The threads paint
//! tiles as usual and pack all of them; a tile becomes a texture when it comes
//! into view, so scrolling uploads a row of tiles now and then and otherwise
//! only moves rectangles. The packed tiles stay on the CPU side.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lean_mem::decompress;
use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::tiles::{Pixels, PxRect, Tile, TileKey, TILE};

/// Textures without a tile that are kept for the next ones.
const SPARE: usize = 8;

const SHADER: &str = "
struct Out { @builtin(position) at: vec4f, @location(0) uv: vec2f, @location(1) @interpolate(flat) color: vec4f }
@group(0) @binding(0) var image: texture_2d<f32>;
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) rect: vec4f, @location(1) color: vec4f, @location(2) window: vec2f) -> Out {
    let corner = vec2f(f32(i & 1u), f32(i >> 1u));
    let at = rect.xy + corner * rect.zw;
    var out: Out;
    out.at = vec4f(at.x / window.x * 2.0 - 1.0, 1.0 - at.y / window.y * 2.0, 0.0, 1.0);
    out.uv = corner * rect.zw;
    out.color = color;
    return out;
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
    let last = textureDimensions(image) - vec2u(1u);
    return textureLoad(image, min(vec2u(in.uv), last), 0) * in.color;
}
";

struct Texture {
    texture: wgpu::Texture,
    group: wgpu::BindGroup,
    rgba: bool,
}

/// What a rectangle shows.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Tile(TileKey),
    White,
    Toolbar,
    Window,
}

/// Draws frames on the GPU.
pub struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    textures: HashMap<Source, Texture>,
    spare: Vec<Texture>,
    quads: Vec<(Source, [f32; 10])>,
    bytes: Vec<u8>,
    /// Bytes sent to textures since the start.
    pub uploaded: u64,
}

fn vertices(quads: &[(Source, [f32; 10])]) -> Vec<u8> {
    quads.iter().flat_map(|q| q.1).flat_map(f32::to_le_bytes).collect()
}

impl Gpu {
    /// Prepares drawing into a window.
    ///
    /// # Errors
    ///
    /// If there is no GPU that can.
    pub fn new(window: Arc<Window>) -> Result<Gpu, String> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window).map_err(|e| e.to_string())?;
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            ..Default::default()
        };
        let adapter = pollster::block_on(instance.request_adapter(&options)).map_err(|e| e.to_string())?;
        let wanted = wgpu::DeviceDescriptor { memory_hints: wgpu::MemoryHints::MemoryUsage, ..Default::default() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wanted)).map_err(|e| e.to_string())?;
        let mut config =
            surface.get_default_config(&adapter, size.width.max(1), size.height.max(1)).ok_or("no surface format")?;
        config.format = wgpu::TextureFormat::Bgra8Unorm;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        // Every frame in flight is a buffer of the size of the window.
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x2];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 40,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let mut gpu = Gpu {
            surface,
            device,
            queue,
            config,
            pipeline,
            layout,
            textures: HashMap::new(),
            spare: Vec::new(),
            quads: Vec::new(),
            bytes: Vec::new(),
            uploaded: 0,
        };
        gpu.upload(Source::White, (1, 1), false, &[255; 4]);
        Ok(gpu)
    }

    /// The window has another size.
    pub fn resize(&mut self, width: u32, height: u32) {
        if (self.config.width, self.config.height) != (width, height) {
            (self.config.width, self.config.height) = (width, height);
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Bytes of the textures that were made here.
    pub fn texture_bytes(&self) -> usize {
        let all = self.textures.values().chain(&self.spare);
        all.map(|t| t.texture.width() as usize * t.texture.height() as usize * 4).sum()
    }

    fn upload(&mut self, source: Source, (width, height): (u32, u32), rgba: bool, bytes: &[u8]) {
        let fits = |t: &Texture| t.rgba == rgba && (t.texture.width(), t.texture.height()) == (width, height);
        let old = self.textures.remove(&source).filter(fits);
        let spare = || self.spare.iter().position(fits).map(|i| self.spare.swap_remove(i));
        let texture = old.or_else(spare).unwrap_or_else(|| {
            let format = if rgba { wgpu::TextureFormat::Rgba8Unorm } else { wgpu::TextureFormat::Bgra8Unorm };
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = texture.create_view(&Default::default());
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            Texture { texture, group, rgba }
        });
        self.queue.write_texture(
            texture.texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: None },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.uploaded += bytes.len() as u64;
        self.textures.insert(source, texture);
    }

    fn quad(&mut self, source: Source, r: PxRect, color: [f32; 4]) {
        let [x, y, w, h] = [r.x, r.y, r.w, r.h].map(|v| v as f32);
        let [red, green, blue, alpha] = color;
        let window = [self.config.width as f32, self.config.height as f32];
        self.quads.push((source, [x, y, w, h, red, green, blue, alpha, window[0], window[1]]));
    }

    /// Adds a rectangle of a premultiplied colour.
    pub(crate) fn rect(&mut self, r: PxRect, color: u32) {
        let [a, r8, g, b] = color.to_be_bytes().map(|c| f32::from(c) / 255.0);
        if r.w > 0 && r.h > 0 {
            self.quad(Source::White, r, [r8, g, b, a]);
        }
    }

    /// Adds a tile at a place.
    pub(crate) fn tile(&mut self, key: TileKey, tile: &Tile, x: i32, y: i32) {
        let at = PxRect::new(x, y, tile.width as i32, tile.height as i32);
        let source = Source::Tile(key);
        if let Pixels::Solid(c) = tile.pixels {
            return self.rect(at, c);
        }
        if !self.textures.contains_key(&source) {
            let mut bytes = std::mem::take(&mut self.bytes);
            let rgba = match &tile.pixels {
                Pixels::Packed(codec, data) => {
                    bytes.resize((tile.width * tile.height * 4) as usize, 0);
                    // The data never left the process, so this cannot fail.
                    let _ = decompress(*codec, data, &mut bytes);
                    true
                }
                Pixels::Bitmap(p) => {
                    bytes.clear();
                    bytes.extend(p.iter().flat_map(|p| p.to_le_bytes()));
                    false
                }
                Pixels::Solid(_) => false,
            };
            self.upload(source, (tile.width, tile.height), rgba, &bytes);
            self.bytes = bytes;
        }
        self.quad(source, at, [1.0; 4]);
    }

    fn image(&mut self, source: Source, pixels: Option<&[u32]>, (width, height): (u32, u32)) {
        if let Some(pixels) = pixels {
            let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
            self.upload(source, (width, height), false, &bytes);
        }
        if self.textures.contains_key(&source) {
            self.quad(source, PxRect::new(0, 0, width as i32, height as i32), [1.0; 4]);
        }
    }

    /// Adds the toolbar; without pixels, it is the one from before.
    pub(crate) fn toolbar(&mut self, pixels: Option<&[u32]>, size: (u32, u32)) {
        self.image(Source::Toolbar, pixels, size);
    }

    /// Whether there is a toolbar from before.
    pub(crate) fn has_toolbar(&self) -> bool {
        self.textures.contains_key(&Source::Toolbar)
    }

    /// Adds the whole window, composed by the CPU.
    pub fn window(&mut self, pixels: &[u32], size: (u32, u32)) {
        self.image(Source::Window, Some(pixels), size);
    }

    /// Draws what was added and returns whether the surface presented a frame.
    ///
    /// # Errors
    ///
    /// If the surface is lost.
    pub fn present(&mut self) -> Result<bool, String> {
        let quads = std::mem::take(&mut self.quads);
        let used: HashSet<Source> = quads.iter().map(|q| q.0).collect();
        let keep = |s: &Source| used.contains(s) || matches!(s, Source::White | Source::Toolbar);
        let gone: Vec<Source> = self.textures.keys().filter(|s| !keep(s)).copied().collect();
        for t in gone.iter().filter_map(|s| self.textures.remove(s)) {
            if self.spare.len() < SPARE && (t.texture.width(), t.texture.height()) == (TILE, TILE) {
                self.spare.push(t);
            }
        }
        use wgpu::CurrentSurfaceTexture as Current;
        let frame = match self.surface.get_current_texture() {
            Current::Success(t) | Current::Suboptimal(t) => t,
            Current::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Ok(false);
            }
            Current::Timeout | Current::Occluded => return Ok(false),
            Current::Lost | Current::Validation => return Err("the surface is lost".into()),
        };
        let view = frame.texture.create_view(&Default::default());
        let buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: &vertices(&quads),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, buffer.slice(..));
            for (i, (source, _)) in quads.iter().enumerate() {
                if let Some(t) = self.textures.get(source) {
                    pass.set_bind_group(0, &t.group, &[]);
                    pass.draw(0..4, i as u32..i as u32 + 1);
                }
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        self.quads = quads;
        self.quads.clear();
        Ok(true)
    }
}
