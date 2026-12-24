//! Text rendering.
//!
//! A platform backend shapes lines and rasterizes glyphs (`text_ct.rs`:
//! CoreText on macOS; `text_cosmic.rs`: cosmic-text elsewhere). This module
//! owns everything else: the glyph atlases, the shaped-line cache and the
//! instanced quad pipeline that draws glyphs.
//!
//! Glyph bitmaps are coverage masks cached per sub-pixel phase, so a glyph
//! lands on its true fractional x while every quad stays on whole pixels —
//! no filtering, no blur. Colour glyphs (emoji) live in a second, lazily
//! created RGBA atlas.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use bytemuck::{Pod, Zeroable};

use crate::gpu_buf::FrameBuffer;

#[cfg(all(target_os = "macos", not(feature = "cosmic")))]
#[path = "text_ct.rs"]
mod backend;
#[cfg(any(not(target_os = "macos"), feature = "cosmic"))]
#[path = "text_cosmic.rs"]
mod backend;

use backend::Backend;
pub use backend::code_font_installed;

const ATLAS_SIZE: u32 = 2048;
const COLOR_ATLAS_SIZE: u32 = 1024;
/// Glyph instances the GPU buffer starts with; it doubles on demand.
const INITIAL_GLYPHS: usize = 4 * 1024;
/// Hard ceiling per frame, so a pathological frame can't allocate without
/// bound.
const MAX_GLYPHS: usize = 256 * 1024;
/// Shaped-line cache entries older than this many frames are evicted.
/// 240 frames ≈ 4 seconds at 60 fps — enough to survive scroll bounces.
const LINE_CACHE_RETAIN_FRAMES: u64 = 240;
/// Horizontal sub-pixel phases a glyph is rasterized at.
pub(crate) const SUBPIXEL_BINS: u8 = 4;

/// One glyph of a shaped line, relative to the line's pen origin.
#[derive(Copy, Clone)]
pub(crate) struct ShapedGlyph {
    /// Backend face id.
    pub font: u32,
    pub glyph: u16,
    pub x: f32,
    /// Offset below the baseline.
    pub y: f32,
}

/// Identity of one rasterized glyph bitmap.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RasterKey {
    pub font: u32,
    pub glyph: u16,
    /// Sub-pixel phase, `0..SUBPIXEL_BINS`.
    pub bin: u8,
    /// Rasterized for dark text on a light background (font smoothing is
    /// polarity-dependent).
    pub on_light: bool,
}

/// A rasterized glyph: `w*h` coverage bytes, or `w*h*4` premultiplied RGBA
/// when `color`.
pub(crate) struct Raster {
    pub w: u32,
    pub h: u32,
    /// Pixels from the pen position to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline up to the bitmap's top edge.
    pub top: i32,
    pub color: bool,
    pub data: Vec<u8>,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub(crate) struct GlyphInstance {
    /// `(x, y, w, h)` in pixels.
    rect: [f32; 4],
    /// `(u0, v0, u1, v1)`.
    uv: [f32; 4],
    color: [f32; 4],
    /// 0 = coverage mask, 1 = colour bitmap.
    flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct ScreenUniforms {
    pub size: [f32; 2],
    pub _pad: [f32; 2],
}

struct CachedLine {
    glyphs: Vec<ShapedGlyph>,
    /// Total horizontal advance of the shaped line, in pixels.
    width: f32,
    /// Baseline below the top of the line box.
    baseline: f32,
    last_frame: u64,
}

/// Which face to shape with. `Mono*` for the editor/terminal (where the
/// cursor math assumes a fixed cell), `Ui*` (proportional) for the chrome.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub enum FontKind {
    Mono,
    Ui,
    MonoBold,
    MonoItalic,
    /// Medium weight: active tabs, selected rows, buttons.
    UiMedium,
    /// Semibold: headings.
    UiBold,
    /// Emphasis in prose.
    UiItalic,
    /// The interface icon font (Codicons); text is one glyph per icon.
    Icons,
    /// The file-type icon font (Seti).
    FileIcons,
}

#[derive(Copy, Clone)]
struct AtlasEntry {
    uv: [f32; 4],
    /// Pixel width/height of the glyph image.
    px_size: [f32; 2],
    /// Pixel offset from the pen position (on the baseline) to the image's
    /// top-left.
    px_offset: [f32; 2],
    color: bool,
    /// Whitespace or an unrenderable glyph: nothing to draw.
    empty: bool,
}

const EMPTY_ENTRY: AtlasEntry = AtlasEntry { uv: [0.0; 4], px_size: [0.0; 2], px_offset: [0.0; 2], color: false, empty: true };

/// Start whatever font discovery the backend needs, off the main thread.
pub fn prefetch_font_system() {
    backend::prefetch();
}

/// A rasterized glyph waiting for the batched atlas upload.
struct PendingGlyph {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    data: Vec<u8>,
}

/// Simple shelf allocator for the glyph atlas. Each "shelf" is a horizontal
/// strip of fixed height; glyphs pack left-to-right within a shelf, new
/// shelves open below when a glyph won't fit.
struct ShelfAllocator {
    width: u32,
    height: u32,
    cursor_x: u32,
    cursor_y: u32,
    shelf_height: u32,
}

impl ShelfAllocator {
    fn new(width: u32, height: u32) -> Self {
        Self { width, height, cursor_x: 0, cursor_y: 0, shelf_height: 0 }
    }

    /// Reserve a `(w, h)` region. Returns the top-left pixel coords, or None
    /// when the atlas is full. We pad with 1px so neighbours don't bleed.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return Some((0, 0));
        }
        let pad = 1;
        let w = w + pad;
        let h = h + pad;
        if w > self.width {
            return None;
        }
        if self.cursor_x + w > self.width {
            self.cursor_y += self.shelf_height;
            self.cursor_x = 0;
            self.shelf_height = 0;
        }
        if self.cursor_y + h > self.height {
            return None;
        }
        let (x, y) = (self.cursor_x, self.cursor_y);
        self.cursor_x += w;
        self.shelf_height = self.shelf_height.max(h);
        Some((x, y))
    }
}

/// FxHash: the cache keys here are small integers and pre-hashed text, where
/// SipHash's DoS resistance buys nothing and costs a visible slice of every
/// frame.
#[derive(Default)]
struct FxHasher(u64);
impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64);
    }
    fn write_u16(&mut self, v: u16) {
        self.write_u64(v as u64);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}
type FxBuild = BuildHasherDefault<FxHasher>;

/// 64-bit hash of a line's text, 8 bytes at a time.
fn hash_text(s: &str) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let bytes = s.as_bytes();
    let mut h = (bytes.len() as u64).wrapping_mul(K);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ v).wrapping_mul(K);
        h ^= h >> 29;
    }
    let mut tail = 0u64;
    for (i, &b) in chunks.remainder().iter().enumerate() {
        tail |= (b as u64) << (i * 8);
    }
    h = (h ^ tail).wrapping_mul(K);
    h ^ (h >> 32)
}

pub struct TextRenderer {
    backend: Backend,
    device: wgpu::Device,

    atlas_texture: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    allocator: ShelfAllocator,
    /// RGBA atlas for colour glyphs, created the first time one is drawn.
    color_atlas: Option<wgpu::Texture>,
    color_allocator: ShelfAllocator,
    glyph_cache: HashMap<RasterKey, AtlasEntry, FxBuild>,
    /// Glyph bitmaps rasterized this frame, uploaded in `flush` with one
    /// `write_texture` per atlas shelf instead of one per glyph (each upload
    /// allocates a GPU staging buffer, which bloated graphics memory).
    pending: Vec<PendingGlyph>,
    pending_color: Vec<PendingGlyph>,
    /// Code / UI families currently in effect.
    families: (String, String),

    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    instance_buf: FrameBuffer,
    uniform_buf: wgpu::Buffer,
    /// Last screen size written to `uniform_buf` (it only changes on resize).
    last_screen: [f32; 2],

    cpu: Vec<GlyphInstance>,
    /// Index of the first glyph that belongs to the overlay layer.
    overlay_split: u32,
    layer_splits: Vec<u32>,

    /// Shaped-line cache, keyed by (text hash, size×100, font kind).
    line_cache: HashMap<(u64, u32, u8), CachedLine, FxBuild>,
    /// Horizontal clip window `(x0, x1)` applied to glyph quads while set.
    /// Used by the editor so horizontally-scrolled text doesn't overdraw the
    /// gutter or the panels to its right.
    pub clip_x: Option<(f32, f32)>,
    /// Vertical clip window `(y0, y1)`, likewise (the code canvas's tiles).
    pub clip_y: Option<(f32, f32)>,
    /// Monotonic frame counter for cache eviction.
    current_frame: u64,
    /// Quantized font size → monospace cell advance (pixels).
    char_width_cache: HashMap<u32, f32, FxBuild>,
    /// Device pixels per logical pixel (2 on Retina). Callers work in
    /// logical pixels; glyphs are shaped, rasterized and placed in device
    /// pixels so they stay sharp.
    scale: f32,
    /// Bumped whenever glyphs move in the atlas (a reset, new fonts): kept
    /// glyph instances are stale then (`pane_cache.rs`).
    atlas_epoch: u64,
}

impl TextRenderer {
    pub fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let t = std::time::Instant::now();
        let backend = Backend::new();
        tracing::info!("text backend ready in {} ms", t.elapsed().as_millis());

        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph-atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        // No explicit clear: wgpu zero-initializes new textures.

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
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
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("text-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(3),
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("text-pl"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("text-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GlyphInstance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x4,
                        1 => Float32x4,
                        2 => Float32x4,
                        3 => Uint32,
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let instance_buf = FrameBuffer::new(
            device,
            "text-instances",
            wgpu::BufferUsages::VERTEX,
            (std::mem::size_of::<GlyphInstance>() * INITIAL_GLYPHS) as u64,
        );
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("text-ubo"),
            size: std::mem::size_of::<ScreenUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Until a colour glyph shows up the mask atlas stands in for the
        // colour atlas binding (it is never sampled through it).
        let bind_group = Self::make_bind_group(device, &bind_group_layout, &uniform_buf, &atlas_view, &sampler, &atlas_view);

        let mut me = Self {
            backend,
            device: device.clone(),
            atlas_texture,
            atlas_view,
            allocator: ShelfAllocator::new(ATLAS_SIZE, ATLAS_SIZE),
            color_atlas: None,
            color_allocator: ShelfAllocator::new(COLOR_ATLAS_SIZE, COLOR_ATLAS_SIZE),
            glyph_cache: HashMap::default(),
            pending: Vec::new(),
            pending_color: Vec::new(),
            families: (String::new(), String::new()),
            pipeline,
            sampler,
            bind_group_layout,
            bind_group,
            instance_buf,
            uniform_buf,
            last_screen: [0.0; 2],
            cpu: Vec::with_capacity(INITIAL_GLYPHS),
            overlay_split: 0,
            layer_splits: Vec::new(),
            atlas_epoch: 0,
            line_cache: HashMap::default(),
            clip_x: None,
            clip_y: None,
            current_frame: 0,
            char_width_cache: HashMap::default(),
            scale: 1.0,
        };
        me.families = me.backend.set_families("", "");
        me
    }

    fn make_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        uniform_buf: &wgpu::Buffer,
        mask: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
        color: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("text-bg"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(mask) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(color) },
            ],
        })
    }

    /// Code / UI families in effect.
    pub fn families(&self) -> &(String, String) {
        &self.families
    }

    /// Families the settings page offers, "" (default) first.
    pub fn font_options(&mut self, code: bool) -> Vec<String> {
        self.backend.font_options(code)
    }

    /// Forget everything derived from the current faces.
    fn clear_caches(&mut self) {
        self.atlas_epoch += 1;
        self.line_cache.clear();
        self.glyph_cache.clear();
        self.char_width_cache.clear();
        self.pending.clear();
        self.pending_color.clear();
        // Old glyphs are never sampled again; new ones overwrite the atlas
        // from the top (strip uploads include their zero padding).
        self.allocator = ShelfAllocator::new(ATLAS_SIZE, ATLAS_SIZE);
        self.color_allocator = ShelfAllocator::new(COLOR_ATLAS_SIZE, COLOR_ATLAS_SIZE);
    }

    /// Use `code` / `ui` font families (empty = automatic). Returns the
    /// families in effect.
    pub fn set_families(&mut self, code: &str, ui: &str) -> (String, String) {
        let picked = self.backend.set_families(code, ui);
        if picked != self.families {
            self.families = picked.clone();
            self.clear_caches();
            tracing::info!("fonts: code = {}, ui = {}", picked.0, picked.1);
        }
        picked
    }

    /// Platform font smoothing (stem darkening) on or off.
    pub fn set_smoothing(&mut self, on: bool) {
        if self.backend.set_smoothing(on) {
            self.glyph_cache.clear();
            self.pending.clear();
            self.pending_color.clear();
            self.allocator = ShelfAllocator::new(ATLAS_SIZE, ATLAS_SIZE);
            self.color_allocator = ShelfAllocator::new(COLOR_ATLAS_SIZE, COLOR_ATLAS_SIZE);
        }
    }

    /// Pixel advance of one monospace cell at `size`.
    /// Change the device scale (window moved to a display with another
    /// density). Cached shapes are per device size, so they stay valid.
    pub fn set_scale(&mut self, scale: f32) {
        let scale = scale.clamp(0.5, 4.0);
        if (scale - self.scale).abs() > f32::EPSILON {
            self.scale = scale;
            self.char_width_cache.clear();
        }
    }

    pub fn monospace_char_width(&mut self, size: f32) -> f32 {
        let key = (size * 100.0) as u32;
        if let Some(&w) = self.char_width_cache.get(&key) {
            return w;
        }
        let width = self.backend.mono_advance(size * self.scale) / self.scale;
        self.char_width_cache.insert(key, width);
        width
    }

    pub fn begin_frame(&mut self, frame: u64) {
        self.cpu.clear();
        self.current_frame = frame;
        self.overlay_split = 0;
        self.layer_splits.clear();
    }

    /// Start a new z-layer (pairs with `SolidQuadPipeline::mark_layer`).
    pub fn mark_layer(&mut self) {
        self.layer_splits.push(self.cpu.len() as u32);
    }

    fn draw_range<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, start: u32, end: u32) {
        let cap = self.instance_buf.capacity() / std::mem::size_of::<GlyphInstance>() as u64;
        let end = end.min(cap as u32);
        if end <= start {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instance_buf.buffer().slice(..));
        pass.draw(0..6, start..end);
    }

    pub fn record_layer<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, i: usize) {
        let total = self.cpu.len() as u32;
        let start = if i == 0 { 0 } else { self.layer_splits.get(i - 1).copied().unwrap_or(total) };
        let end = self.layer_splits.get(i).copied().unwrap_or(total);
        self.draw_range(pass, start, end);
    }

    /// Mark the boundary between the pre-overlay and overlay text layers.
    pub fn mark_overlay_start(&mut self) {
        self.overlay_split = self.cpu.len() as u32;
    }

    /// The pane cache (`pane_cache.rs`): glyphs queued so far this frame,
    /// layers begun, where layer `i` starts, a copy of some, queueing
    /// copies again, and the atlas generation they are valid for.
    pub fn len(&self) -> usize {
        self.cpu.len()
    }

    pub fn layer_count(&self) -> usize {
        self.layer_splits.len() + 1
    }

    pub fn layer_start(&self, i: usize) -> usize {
        if i == 0 { 0 } else { self.layer_splits.get(i - 1).map_or(self.cpu.len(), |&s| s as usize) }
    }

    pub(crate) fn copy_range(&self, a: usize, b: usize) -> Vec<GlyphInstance> {
        self.cpu[a.min(self.cpu.len())..b.min(self.cpu.len())].to_vec()
    }

    pub(crate) fn extend_from(&mut self, v: &[GlyphInstance]) {
        let room = MAX_GLYPHS.saturating_sub(self.cpu.len());
        self.cpu.extend_from_slice(&v[..v.len().min(room)]);
    }

    pub fn atlas_epoch(&self) -> u64 {
        self.atlas_epoch
    }

    /// Drop shaped-line cache entries that haven't been used recently.
    /// Called at end of frame.
    pub fn end_frame(&mut self) {
        let cutoff = self.current_frame.saturating_sub(LINE_CACHE_RETAIN_FRAMES);
        self.line_cache.retain(|_, v| v.last_frame >= cutoff);
    }

    /// Diagnostic: `(instances this frame, CPU capacity, GPU buffer bytes, cached lines)`.
    pub fn mem_report(&self) -> (usize, usize, u64, usize) {
        (self.cpu.len(), self.cpu.capacity(), self.instance_buf.capacity(), self.line_cache.len())
    }

    /// Diagnostic: how many shaped lines we're currently caching.
    pub fn line_cache_size(&self) -> usize {
        self.line_cache.len()
    }

    /// Shape and queue glyphs for `text` starting at pixel position `(x, y)`
    /// where `y` is the *top* of the line box. Color is sRGB-encoded.
    pub fn draw_text(&mut self, queue: &wgpu::Queue, text: &str, x: f32, y: f32, size: f32, color: [f32; 4]) {
        self.draw_text_kind(queue, text, x, y, size, color, FontKind::Mono);
    }

    fn line_key(text: &str, size: f32, kind: FontKind) -> (u64, u32, u8) {
        // Quantize size to 1/100 px so e.g. 13.999 and 14.0 share an entry.
        (hash_text(text), (size * 100.0) as u32, kind as u8)
    }

    /// Make sure `text` is in the shaped-line cache; returns its key.
    fn ensure_line(&mut self, text: &str, size: f32, kind: FontKind) -> (u64, u32, u8) {
        let key = Self::line_key(text, size, kind);
        if !self.line_cache.contains_key(&key) {
            let mut glyphs = Vec::new();
            let width = self.backend.shape(text, size, kind, &mut glyphs);
            glyphs.shrink_to_fit();
            // The line box is 1.3 em tall with the face's own ascent+descent
            // centered in it.
            let (ascent, descent) = self.backend.metrics(size, kind);
            let line_h = (size * 1.3).round();
            let baseline = (line_h - (ascent + descent)) * 0.5 + ascent;
            self.line_cache.insert(key, CachedLine { glyphs, width, baseline, last_frame: self.current_frame });
        }
        key
    }

    /// Like `draw_text` but with an explicit face.
    pub fn draw_text_kind(&mut self, queue: &wgpu::Queue, text: &str, x: f32, y: f32, size: f32, color: [f32; 4], kind: FontKind) {
        if text.is_empty() {
            return;
        }
        // Logical → device pixels.
        let sc = self.scale;
        let (x, y, size) = (x * sc, y * sc, size * sc);
        let clip_x = self.clip_x.map(|(a, b)| (a * sc, b * sc));
        let clip_y = self.clip_y.map(|(a, b)| (a * sc, b * sc));
        let key = self.ensure_line(text, size, kind);
        // Borrow the glyph list out of the cache for the duration of the
        // draw (no clone), then hand it back.
        let (glyphs, baseline) = {
            let line = self.line_cache.get_mut(&key).expect("just ensured");
            line.last_frame = self.current_frame;
            (std::mem::take(&mut line.glyphs), line.baseline)
        };
        let base_y = (y + baseline).round();
        let luma = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
        let on_light = luma < 0.5;
        let bins = SUBPIXEL_BINS as f32;

        for g in &glyphs {
            // Sub-pixel phase from the true fractional x; whole-pixel quad.
            let fx = x + g.x;
            let mut ix = fx.floor();
            let mut bin = ((fx - ix) * bins).round() as u8;
            if bin >= SUBPIXEL_BINS {
                bin = 0;
                ix += 1.0;
            }
            let rkey = RasterKey { font: g.font, glyph: g.glyph, bin, on_light };
            let entry = match self.glyph_cache.get(&rkey) {
                Some(e) => *e,
                None => self.rasterize(queue, rkey),
            };
            if entry.empty {
                continue;
            }

            let mut gx = ix + entry.px_offset[0];
            let mut gy = base_y + g.y.round() + entry.px_offset[1];
            let mut gw = entry.px_size[0];
            let mut gh = entry.px_size[1];
            let mut uv = entry.uv;
            if let Some((cy0, cy1)) = clip_y {
                if gy + gh <= cy0 || gy >= cy1 {
                    continue;
                }
                let full_h = gh.max(0.0001);
                let dv = uv[3] - uv[1];
                if gy < cy0 {
                    let cut = cy0 - gy;
                    uv[1] += dv * (cut / full_h);
                    gy = cy0;
                    gh -= cut;
                }
                if gy + gh > cy1 {
                    let cut = gy + gh - cy1;
                    uv[3] -= dv * (cut / full_h);
                    gh -= cut;
                }
                if gh <= 0.0 {
                    continue;
                }
            }
            if let Some((cx0, cx1)) = clip_x {
                if gx + gw <= cx0 || gx >= cx1 {
                    continue;
                }
                let full_w = gw.max(0.0001);
                let du = uv[2] - uv[0];
                if gx < cx0 {
                    let cut = cx0 - gx;
                    uv[0] += du * (cut / full_w);
                    gx = cx0;
                    gw -= cut;
                }
                if gx + gw > cx1 {
                    let cut = gx + gw - cx1;
                    uv[2] -= du * (cut / full_w);
                    gw -= cut;
                }
                if gw <= 0.0 {
                    continue;
                }
            }
            if self.cpu.len() < MAX_GLYPHS {
                self.cpu.push(GlyphInstance { rect: [gx, gy, gw, gh], uv, color, flags: entry.color as u32 });
            }
        }

        if let Some(line) = self.line_cache.get_mut(&key) {
            line.glyphs = glyphs;
        }
    }

    /// Measured pixel width of `text` shaped in `kind` at `size`. Populates the
    /// shaped-line cache (so a following `draw_text_kind` is free).
    pub fn measure_width(&mut self, text: &str, size: f32, kind: FontKind) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let key = self.ensure_line(text, size * self.scale, kind);
        let line = self.line_cache.get_mut(&key).expect("just ensured");
        line.last_frame = self.current_frame;
        line.width / self.scale
    }

    /// Wipe the mask atlas + its cache entries. Used when the shelf allocator
    /// runs out of room: subsequent draws re-rasterize on demand. The hot
    /// working set re-fills inside one frame, so there's at most one tearing
    /// frame.
    fn reset_atlas(&mut self, color: bool) {
        self.atlas_epoch += 1;
        if color {
            self.color_allocator = ShelfAllocator::new(COLOR_ATLAS_SIZE, COLOR_ATLAS_SIZE);
            self.pending_color.clear();
        } else {
            self.allocator = ShelfAllocator::new(ATLAS_SIZE, ATLAS_SIZE);
            self.pending.clear();
        }
        self.glyph_cache.retain(|_, e| e.color != color);
        tracing::info!("glyph atlas reset (full, color = {color})");
    }

    fn ensure_color_atlas(&mut self) {
        if self.color_atlas.is_some() {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph-atlas-color"),
            size: wgpu::Extent3d { width: COLOR_ATLAS_SIZE, height: COLOR_ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.bind_group =
            Self::make_bind_group(&self.device, &self.bind_group_layout, &self.uniform_buf, &self.atlas_view, &self.sampler, &view);
        self.color_atlas = Some(tex);
    }

    fn rasterize(&mut self, _queue: &wgpu::Queue, key: RasterKey) -> AtlasEntry {
        let Some(image) = self.backend.rasterize(key) else {
            self.glyph_cache.insert(key, EMPTY_ENTRY);
            return EMPTY_ENTRY;
        };
        let (w, h) = (image.w, image.h);
        if w == 0 || h == 0 {
            self.glyph_cache.insert(key, EMPTY_ENTRY);
            return EMPTY_ENTRY;
        }
        if image.color {
            self.ensure_color_atlas();
        }
        let alloc = |me: &mut Self| if image.color { me.color_allocator.alloc(w, h) } else { me.allocator.alloc(w, h) };
        let (ax, ay) = match alloc(self) {
            Some(p) => p,
            None => {
                // Atlas full — reset and retry. Cheap because the texture
                // stays allocated; only the CPU-side bookkeeping clears.
                self.reset_atlas(image.color);
                match alloc(self) {
                    Some(p) => p,
                    None => return EMPTY_ENTRY,
                }
            }
        };
        let atlas_f = if image.color { COLOR_ATLAS_SIZE } else { ATLAS_SIZE } as f32;
        let entry = AtlasEntry {
            uv: [ax as f32 / atlas_f, ay as f32 / atlas_f, (ax + w) as f32 / atlas_f, (ay + h) as f32 / atlas_f],
            px_size: [w as f32, h as f32],
            px_offset: [image.left as f32, -image.top as f32],
            color: image.color,
            empty: false,
        };
        let pending = PendingGlyph { x: ax, y: ay, w, h, data: image.data };
        if image.color { self.pending_color.push(pending) } else { self.pending.push(pending) }
        self.glyph_cache.insert(key, entry);
        entry
    }

    /// Upload this frame's new glyphs. Glyphs in one shelf share a `y` and
    /// are allocated left to right, so the strip from the first new glyph to
    /// the last one in a shelf holds only new (or never-used, zero) texels and
    /// can be written in one go without disturbing older glyphs.
    fn upload_pending(queue: &wgpu::Queue, texture: &wgpu::Texture, pending: &mut Vec<PendingGlyph>, bpp: u32) {
        if pending.is_empty() {
            return;
        }
        pending.sort_unstable_by_key(|g| (g.y, g.x));
        let mut i = 0;
        let mut strip: Vec<u8> = Vec::new();
        while i < pending.len() {
            let y = pending[i].y;
            let mut j = i;
            while j < pending.len() && pending[j].y == y {
                j += 1;
            }
            let shelf = &pending[i..j];
            let x0 = shelf[0].x;
            let x1 = shelf.iter().map(|g| g.x + g.w).max().unwrap_or(x0);
            let h = shelf.iter().map(|g| g.h).max().unwrap_or(0);
            let sw = x1 - x0;
            strip.clear();
            strip.resize((sw * h * bpp) as usize, 0);
            for g in shelf {
                let row_bytes = (g.w * bpp) as usize;
                for row in 0..g.h {
                    let src = (row * g.w * bpp) as usize;
                    let dst = ((row * sw + (g.x - x0)) * bpp) as usize;
                    strip[dst..dst + row_bytes].copy_from_slice(&g.data[src..src + row_bytes]);
                }
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x: x0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                &strip,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(sw * bpp), rows_per_image: Some(h) },
                wgpu::Extent3d { width: sw, height: h, depth_or_array_layers: 1 },
            );
            i = j;
        }
        pending.clear();
    }

    pub fn flush(&mut self, queue: &wgpu::Queue, screen: ScreenUniforms) {
        Self::upload_pending(queue, &self.atlas_texture, &mut self.pending, 1);
        if let Some(tex) = &self.color_atlas {
            Self::upload_pending(queue, tex, &mut self.pending_color, 4);
        }
        if screen.size != self.last_screen {
            self.last_screen = screen.size;
            queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&screen));
        }
        self.instance_buf.write(&self.device, queue, bytemuck::cast_slice(&self.cpu));
    }

    /// Call once the frame's commands are submitted (see `FrameBuffer`).
    pub fn after_submit(&mut self) {
        self.instance_buf.after_submit();
    }

    pub fn record<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        self.draw_range(pass, 0, self.cpu.len() as u32);
    }

    pub fn record_pre_overlay<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let end = if self.overlay_split > 0 { self.overlay_split } else { self.cpu.len() as u32 };
        self.draw_range(pass, 0, end);
    }

    pub fn record_overlay<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let total = self.cpu.len() as u32;
        if self.overlay_split == 0 || self.overlay_split >= total {
            return;
        }
        self.draw_range(pass, self.overlay_split, total);
    }
}

const SHADER: &str = r#"
struct Uniforms { screen_size: vec2<f32>, _pad: vec2<f32> };
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;
@group(0) @binding(3) var color_atlas: texture_2d<f32>;

struct Inst {
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) flags: u32,
};
struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) @interpolate(flat) flags: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[vi];
    let pos = inst.rect.xy + c * inst.rect.zw;
    var out: VsOut;
    out.clip_pos = vec4<f32>(
        pos.x / u.screen_size.x * 2.0 - 1.0,
        1.0 - pos.y / u.screen_size.y * 2.0,
        0.0,
        1.0,
    );
    out.uv = mix(inst.uv.xy, inst.uv.zw, c);
    out.color = inst.color;
    out.flags = inst.flags;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // The target is not an sRGB format, so colours pass through encoded and
    // blending happens in gamma space — the space the platform rasterizer
    // tuned its coverage (and its stem darkening) for.
    if (in.flags == 1u) {
        // Colour glyph: premultiplied RGBA.
        let c = textureSampleLevel(color_atlas, atlas_sampler, in.uv, 0.0);
        if (c.a <= 0.0) {
            discard;
        }
        return vec4<f32>(c.rgb / c.a, c.a * in.color.a);
    }
    let a = textureSampleLevel(atlas, atlas_sampler, in.uv, 0.0).r;
    return vec4<f32>(in.color.rgb, in.color.a * a);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(SHADER).expect("shader must parse");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
            .validate(&module)
            .expect("shader must validate");
    }

    #[test]
    fn text_hash_separates_similar_lines() {
        let a = hash_text("    let x = 1;");
        assert_eq!(a, hash_text("    let x = 1;"));
        assert_ne!(a, hash_text("    let x = 2;"));
        assert_ne!(hash_text("a"), hash_text("a\0"));
        assert_ne!(hash_text(""), hash_text(" "));
    }

    #[test]
    fn shelf_allocator_wraps_and_fills() {
        let mut a = ShelfAllocator::new(16, 16);
        assert_eq!(a.alloc(7, 7), Some((0, 0)));
        assert_eq!(a.alloc(7, 7), Some((8, 0)));
        // Third doesn't fit on the first shelf.
        assert_eq!(a.alloc(7, 7), Some((0, 8)));
        assert_eq!(a.alloc(7, 7), Some((8, 8)));
        assert_eq!(a.alloc(7, 7), None);
    }

    /// The backend must produce a fixed grid for ASCII code and real
    /// coverage for a glyph.
    #[test]
    fn backend_shapes_and_rasterizes() {
        let mut b = Backend::new();
        b.set_families("", "");
        let adv = b.mono_advance(14.0);
        assert!(adv > 4.0 && adv < 14.0, "cell advance {adv}");
        let mut glyphs = Vec::new();
        let w = b.shape("fn main() {}", 14.0, FontKind::Mono, &mut glyphs);
        assert!((w - 12.0 * adv).abs() < 0.01, "width {w} vs {}", 12.0 * adv);
        // Spaces carry no glyph.
        assert_eq!(glyphs.len(), 10);
        assert!((glyphs[2].x - 3.0 * adv).abs() < 0.01);

        let mut ui = Vec::new();
        let uw = b.shape("Explorer", 13.0, FontKind::Ui, &mut ui);
        assert!(uw > 30.0 && uw < 80.0, "ui width {uw}");
        assert_eq!(ui.len(), 8);
        // Trailing whitespace still advances (text-field carets rely on it).
        let mut tmp = Vec::new();
        assert!(b.shape("Explorer ", 13.0, FontKind::Ui, &mut tmp) > uw + 1.0);

        let r = b.rasterize(RasterKey { font: glyphs[0].font, glyph: glyphs[0].glyph, bin: 0, on_light: false }).expect("raster");
        assert!(r.w > 2 && r.h > 4 && !r.color);
        assert_eq!(r.data.len(), (r.w * r.h) as usize);
        assert!(r.data.iter().any(|&p| p > 200), "glyph has solid coverage");
        assert!(r.data.iter().filter(|&&p| p == 0).count() > 0, "and empty background");
    }
}
