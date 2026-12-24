//! Textured-quad pipeline for bitmaps: pictures in image tabs, screenshots
//! in the Claude panel's transcript, extension and file-type icons.
//!
//! A set of RGBA8 textures, each identified by a caller-chosen key and drawn
//! into any number of screen rects per frame. Textures hold **premultiplied**
//! alpha (filtering and mipmaps are only correct that way) and are blended
//! accordingly. Sampling is trilinear, so a photo shown far below its size
//! stays smooth, or nearest when the caller wants hard pixel edges (a
//! picture zoomed far in). The textures and the render target are both plain
//! (non-sRGB) formats, so encoded colours pass straight through.
//!
//! Draws belong to the z-layer that was current when they were queued and
//! are recorded between that layer's shapes and its text.

use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 2],
    uv: [f32; 2],
    /// Position relative to the picture's own top-left corner, in pixels:
    /// what the transparency checkerboard is laid out on.
    local: [f32; 2],
    /// Checkerboard cell size in pixels; 0 draws no checkerboard.
    cell: f32,
    /// Opacity the picture is drawn with (1 = as is).
    alpha: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct ScreenUniforms {
    pub size: [f32; 2],
    pub _pad: [f32; 2],
    /// The two colours of the transparency checkerboard.
    pub check_a: [f32; 4],
    pub check_b: [f32; 4],
}

const MAX_QUADS: usize = 2048;
/// Textures kept at once; the least recently drawn goes first.
const MAX_TEXTURES: usize = 64;

struct Tex {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    /// Same texture with the nearest-neighbour sampler.
    bind_nearest: wgpu::BindGroup,
    w: u32,
    h: u32,
    /// When it was last uploaded or drawn, for eviction.
    stamp: u64,
}

/// A run of vertices drawn with one texture binding.
struct Draw {
    key: u64,
    first: u32,
    count: u32,
    layer: u32,
    nearest: bool,
}

/// Bitmaps a pane queued, kept by the pane cache (`pane_cache.rs`).
#[derive(Default)]
pub struct ImageSlice {
    verts: Vec<Vertex>,
    draws: Vec<Draw>,
}

impl ImageSlice {
    /// The same bitmaps in the same places (`IDE2_PANE_CACHE_VERIFY`).
    pub fn same_as(&self, o: &ImageSlice) -> bool {
        bytemuck::cast_slice::<Vertex, u8>(&self.verts) == bytemuck::cast_slice::<Vertex, u8>(&o.verts)
            && self.draws.len() == o.draws.len()
            && self.draws.iter().zip(&o.draws).all(|(a, b)| (a.key, a.first, a.count, a.layer, a.nearest) == (b.key, b.first, b.count, b.layer, b.nearest))
    }
}

/// A destination rect and the part of the texture that goes in it.
#[derive(Clone, Copy)]
pub struct Blit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl Blit {
    /// The whole texture into the rect.
    pub fn full(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h, u0: 0.0, v0: 0.0, u1: 1.0, v1: 1.0 }
    }

    /// The part of this blit inside the clip rect `(x, y, w, h)`, or `None`
    /// when nothing is.
    pub fn clipped(self, clip: (f32, f32, f32, f32)) -> Option<Blit> {
        let (cx0, cy0, cx1, cy1) = (clip.0, clip.1, clip.0 + clip.2, clip.1 + clip.3);
        let (x0, y0, x1, y1) = (self.x.max(cx0), self.y.max(cy0), (self.x + self.w).min(cx1), (self.y + self.h).min(cy1));
        if x1 <= x0 || y1 <= y0 || self.w <= 0.0 || self.h <= 0.0 {
            return None;
        }
        let fu = |x: f32| self.u0 + (x - self.x) / self.w * (self.u1 - self.u0);
        let fv = |y: f32| self.v0 + (y - self.y) / self.h * (self.v1 - self.v0);
        Some(Blit { x: x0, y: y0, w: x1 - x0, h: y1 - y0, u0: fu(x0), v0: fv(y0), u1: fu(x1), v1: fv(y1) })
    }
}

pub struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    vertex_buf: wgpu::Buffer,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,
    textures: std::collections::HashMap<u64, Tex>,
    /// Textures that are never evicted to make room (the icon atlases).
    pinned: std::collections::HashSet<u64>,
    stamp: u64,
    cpu: Vec<Vertex>,
    draws: Vec<Draw>,
    /// Z-layer the next draws go into.
    layer: u32,
    /// What the GPU buffers currently hold, so unchanged frames upload
    /// nothing (each upload is a staging allocation inside wgpu).
    uploaded: Vec<Vertex>,
    last_screen: Option<ScreenUniforms>,
}

impl ImagePipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("image-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image-uniform-bgl"),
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
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image-tex-bgl"),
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("image-layout"),
            bind_group_layouts: &[&uniform_layout, &tex_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("image-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x2],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image-vbo"),
            size: (std::mem::size_of::<Vertex>() * 6 * MAX_QUADS) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image-ubo"),
            size: std::mem::size_of::<ScreenUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image-uniform-bg"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image-sampler-nearest"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        Self {
            pipeline,
            vertex_buf,
            uniform_buf,
            uniform_bg,
            tex_layout,
            sampler,
            sampler_nearest,
            textures: Default::default(),
            pinned: Default::default(),
            stamp: 0,
            cpu: Vec::with_capacity(6 * 64),
            draws: Vec::new(),
            layer: 0,
            uploaded: Vec::new(),
            last_screen: None,
        }
    }

    /// Create (or replace) the bitmap stored under `key` from straight-alpha
    /// pixels (what a PNG decodes to). `rgba` must be `w * h * 4` bytes.
    pub fn set_rgba(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: u64, w: u32, h: u32, rgba: &[u8]) {
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return;
        }
        let mut pm = rgba[..(w * h * 4) as usize].to_vec();
        crate::imgdecode::premultiply(&mut pm);
        self.set_levels(device, queue, key, w, h, &pm, &[]);
    }

    /// Create (or replace) the bitmap stored under `key` from premultiplied
    /// pixels, with its mipmap chain (`mips[0]` is half size, and so on; may
    /// be empty or partial).
    pub fn set_levels(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: u64, w: u32, h: u32, level0: &[u8], mips: &[Vec<u8>]) {
        if w == 0 || h == 0 || level0.len() < (w * h * 4) as usize {
            return;
        }
        if self.textures.len() >= MAX_TEXTURES && !self.textures.contains_key(&key) {
            if let Some(oldest) = self.textures.iter().filter(|(k, _)| !self.pinned.contains(k)).min_by_key(|(_, t)| t.stamp).map(|(k, _)| *k) {
                self.textures.remove(&oldest);
            }
        }
        // Only as many levels as were supplied with the right size.
        let mut levels: Vec<(u32, u32, &[u8])> = vec![(w, h, &level0[..(w * h * 4) as usize])];
        let (mut lw, mut lh) = (w, h);
        for m in mips {
            (lw, lh) = ((lw / 2).max(1), (lh / 2).max(1));
            if m.len() != (lw * lh * 4) as usize {
                break;
            }
            levels.push((lw, lh, m.as_slice()));
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image-texture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_with = |sampler: &wgpu::Sampler| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("image-tex-bg"),
                layout: &self.tex_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                ],
            })
        };
        let (bind, bind_nearest) = (bind_with(&self.sampler), bind_with(&self.sampler_nearest));
        for (level, (lw, lh, data)) in levels.iter().enumerate() {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: Some(*lh) },
                wgpu::Extent3d { width: *lw, height: *lh, depth_or_array_layers: 1 },
            );
        }
        self.stamp += 1;
        self.textures.insert(key, Tex { texture, bind, bind_nearest, w, h, stamp: self.stamp });
    }

    /// Overwrite part (or all) of an existing single-level bitmap with
    /// premultiplied pixels: the next frame of an animation, or one cell of
    /// an icon atlas. Returns false if `key` is not held or the rect does
    /// not fit.
    pub fn write_sub(&mut self, queue: &wgpu::Queue, key: u64, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) -> bool {
        let Some(t) = self.textures.get_mut(&key) else { return false };
        if w == 0 || h == 0 || x + w > t.w || y + h > t.h || rgba.len() < (w * h * 4) as usize {
            return false;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t.texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            &rgba[..(w * h * 4) as usize],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.stamp += 1;
        t.stamp = self.stamp;
        true
    }

    /// Overwrite part of mip level `level` of the bitmap under `key` with
    /// premultiplied pixels (the code canvas's thumbnail atlas keeps every
    /// level itself). The rect is in that level's pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn write_sub_level(&mut self, queue: &wgpu::Queue, key: u64, level: u32, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) -> bool {
        let Some(t) = self.textures.get_mut(&key) else { return false };
        let (lw, lh) = ((t.w >> level).max(1), (t.h >> level).max(1));
        if level >= t.texture.mip_level_count() || w == 0 || h == 0 || x + w > lw || y + h > lh || rgba.len() < (w * h * 4) as usize {
            return false;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t.texture, mip_level: level, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            &rgba[..(w * h * 4) as usize],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.stamp += 1;
        t.stamp = self.stamp;
        true
    }

    /// Pixel size of the bitmap stored under `key`, if it is still held.
    pub fn size(&self, key: u64) -> Option<(u32, u32)> {
        self.textures.get(&key).map(|t| (t.w, t.h))
    }

    /// Keep `key` whatever else is uploaded.
    pub fn pin(&mut self, key: u64) {
        self.pinned.insert(key);
    }

    pub fn contains(&self, key: u64) -> bool {
        self.textures.contains_key(&key)
    }

    /// Drop the bitmap stored under `key` (its tab was closed).
    pub fn remove(&mut self, key: u64) {
        self.pinned.remove(&key);
        self.textures.remove(&key);
    }

    pub fn begin_frame(&mut self) {
        self.cpu.clear();
        self.draws.clear();
        self.layer = 0;
    }

    /// Later draws belong to z-layer `layer`.
    pub fn set_layer(&mut self, layer: u32) {
        self.layer = layer;
    }

    /// Queue the horizontal band `v0..v1` (0 = top, 1 = bottom) of bitmap
    /// `key` into the rect. Callers do aspect-fitting.
    pub fn push_band(&mut self, key: u64, x: f32, y: f32, w: f32, h: f32, v0: f32, v1: f32) {
        self.push(key, Blit { x, y, w, h, u0: 0.0, v0, u1: 1.0, v1 }, false, None);
    }

    /// Queue part of bitmap `key`. `nearest` gives hard pixel edges when
    /// magnified. `checker` = `(picture origin x, y, cell size)` paints a
    /// transparency checkerboard behind it, laid out from that origin so it
    /// moves with the picture.
    pub fn push(&mut self, key: u64, b: Blit, nearest: bool, checker: Option<(f32, f32, f32)>) {
        self.push_with(key, b, nearest, checker, 1.0);
    }

    /// Queue part of bitmap `key` at opacity `alpha` (a dimmed icon).
    pub fn push_alpha(&mut self, key: u64, b: Blit, alpha: f32) {
        self.push_with(key, b, false, None, alpha);
    }

    fn push_with(&mut self, key: u64, b: Blit, nearest: bool, checker: Option<(f32, f32, f32)>, alpha: f32) {
        if self.cpu.len() + 6 > 6 * MAX_QUADS {
            return;
        }
        let Some(t) = self.textures.get_mut(&key) else { return };
        self.stamp += 1;
        t.stamp = self.stamp;
        let (ox, oy, cell) = checker.unwrap_or((0.0, 0.0, 0.0));
        let v = |px: f32, py: f32, u: f32, vv: f32| Vertex { pos: [px, py], uv: [u, vv], local: [px - ox, py - oy], cell, alpha };
        let first = self.cpu.len() as u32;
        let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
        self.cpu.push(v(x0, y0, b.u0, b.v0));
        self.cpu.push(v(x0, y1, b.u0, b.v1));
        self.cpu.push(v(x1, y0, b.u1, b.v0));
        self.cpu.push(v(x1, y0, b.u1, b.v0));
        self.cpu.push(v(x0, y1, b.u0, b.v1));
        self.cpu.push(v(x1, y1, b.u1, b.v1));
        // Consecutive quads of one bitmap go out as a single draw.
        let layer = self.layer;
        match self.draws.last_mut() {
            Some(d) if d.key == key && d.layer == layer && d.nearest == nearest && d.first + d.count == first => d.count += 6,
            _ => self.draws.push(Draw { key, first, count: 6, layer, nearest }),
        }
    }

    /// The pane cache (`pane_cache.rs`): what is queued now…
    pub fn mark(&self) -> (usize, usize) {
        (self.cpu.len(), self.draws.len())
    }

    /// …the draws queued since `m`, their layers counted from `layer0`…
    pub fn since(&self, m: (usize, usize), layer0: u32) -> ImageSlice {
        let base = m.0 as u32;
        ImageSlice {
            verts: self.cpu[m.0.min(self.cpu.len())..].to_vec(),
            draws: self.draws[m.1.min(self.draws.len())..]
                .iter()
                .map(|d| Draw { key: d.key, first: d.first.saturating_sub(base), count: d.count, layer: d.layer.saturating_sub(layer0), nearest: d.nearest })
                .collect(),
        }
    }

    /// …and queueing them again with their layers counted from `layer0`
    /// (bitmaps evicted meanwhile are skipped when drawn).
    pub fn replay(&mut self, s: &ImageSlice, layer0: u32) {
        if s.draws.is_empty() || self.cpu.len() + s.verts.len() > 6 * MAX_QUADS {
            return;
        }
        let base = self.cpu.len() as u32;
        self.cpu.extend_from_slice(&s.verts);
        for d in &s.draws {
            self.stamp += 1;
            if let Some(t) = self.textures.get_mut(&d.key) {
                t.stamp = self.stamp;
            }
            self.draws.push(Draw { key: d.key, first: d.first + base, count: d.count, layer: d.layer + layer0, nearest: d.nearest });
        }
    }

    pub fn flush(&mut self, queue: &wgpu::Queue, screen: ScreenUniforms) {
        if self.last_screen.is_none_or(|l| bytemuck::bytes_of(&l) != bytemuck::bytes_of(&screen)) {
            self.last_screen = Some(screen);
            queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&screen));
        }
        let bytes: &[u8] = bytemuck::cast_slice(&self.cpu);
        if !self.cpu.is_empty() && bytes != bytemuck::cast_slice::<Vertex, u8>(&self.uploaded) {
            queue.write_buffer(&self.vertex_buf, 0, bytes);
            self.uploaded.clear();
            self.uploaded.extend_from_slice(&self.cpu);
        }
    }

    /// Record the draws queued for z-layer `layer`.
    pub fn record_layer<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, layer: u32) {
        let mut bound = false;
        for d in self.draws.iter().filter(|d| d.layer == layer) {
            let Some(t) = self.textures.get(&d.key) else { continue };
            if !bound {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.uniform_bg, &[]);
                pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
                bound = true;
            }
            pass.set_bind_group(1, if d.nearest { &t.bind_nearest } else { &t.bind }, &[]);
            pass.draw(d.first..d.first + d.count, 0..1);
        }
    }
}

const SHADER: &str = r#"
struct Uniforms {
    screen_size: vec2<f32>,
    _pad: vec2<f32>,
    check_a: vec4<f32>,
    check_b: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VsIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) local: vec2<f32>,
    @location(3) cell: vec2<f32>,
};
struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
    @location(2) cell: f32,
    @location(3) alpha: f32,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = vec4<f32>(
        in.pos.x / u.screen_size.x * 2.0 - 1.0,
        1.0 - in.pos.y / u.screen_size.y * 2.0,
        0.0,
        1.0,
    );
    out.uv = in.uv;
    out.local = in.local;
    out.cell = in.cell.x;
    out.alpha = in.cell.y;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Textures hold premultiplied alpha.
    let t = textureSample(tex, samp, in.uv);
    if (in.cell > 0.0) {
        let c = floor(in.local / in.cell);
        let odd = abs(c.x + c.y) % 2.0;
        let bg = mix(u.check_a, u.check_b, odd);
        return vec4<f32>(t.rgb + bg.rgb * (1.0 - t.a), 1.0);
    }
    // Premultiplied: fading scales every channel.
    return t * in.alpha;
}
"#;

#[cfg(test)]
mod tests {
    #[test]
    fn shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(super::SHADER).expect("parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("validate");
    }

    #[test]
    fn clipping_a_blit_crops_its_texture_rect_to_match() {
        use super::Blit;
        let b = Blit::full(0.0, 0.0, 100.0, 50.0);
        // Right half, lower 40 %.
        let c = b.clipped((50.0, 30.0, 500.0, 500.0)).expect("visible");
        assert_eq!((c.x, c.y, c.w, c.h), (50.0, 30.0, 50.0, 20.0));
        assert!((c.u0 - 0.5).abs() < 1e-6 && (c.u1 - 1.0).abs() < 1e-6);
        assert!((c.v0 - 0.6).abs() < 1e-6 && (c.v1 - 1.0).abs() < 1e-6);
        assert!(b.clipped((200.0, 0.0, 10.0, 10.0)).is_none());
    }
}
