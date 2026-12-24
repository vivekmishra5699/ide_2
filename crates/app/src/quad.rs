//! GPU primitive pipeline for all UI chrome.
//!
//! Everything that is not glyph text is drawn here: panel surfaces, tabs,
//! selection overlays, popups, scrollbars, and vector icons. A single
//! instanced draw call covers the whole frame.
//!
//! Each instance is an analytically anti-aliased signed-distance shape:
//!
//! * `Kind::Rect` — box with independent per-corner radii, an optional inset
//!   border, and an optional soft drop shadow.
//! * `Kind::Line` — round-capped segment at any angle. The building block for
//!   stroke icons.
//! * `Kind::Arc`  — ring or partial ring, likewise for icons.
//!
//! Coordinates are physical pixels with a top-left origin and y pointing down.
//! Colors are sRGB in `[0,1]` and are written as-is: the render target is a
//! non-sRGB format, so blending happens in gamma space — the same space CSS,
//! design tools and the platform text rasterizer assume.

use bytemuck::{Pod, Zeroable};

use crate::gpu_buf::FrameBuffer;

/// Discriminates the SDF evaluated in the fragment stage. Kept as `f32`
/// because it rides along in the instance's `params` vector.
mod kind {
    pub const RECT: f32 = 0.0;
    pub const LINE: f32 = 1.0;
    pub const ARC: f32 = 2.0;
}

/// Per-corner radii in the order top-left, top-right, bottom-right,
/// bottom-left — matching the CSS shorthand so it reads the way it looks.
pub type Radii = [f32; 4];

/// Uniform radius on every corner.
pub const fn all(r: f32) -> Radii {
    [r, r, r, r]
}

/// Rounded on top, square on the bottom. Used for tabs.
pub const fn top(r: f32) -> Radii {
    [r, r, 0.0, 0.0]
}

/// Square corners.
pub const SHARP: Radii = [0.0; 4];

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct Instance {
    /// Bounding box the vertex stage expands: `(center.x, center.y,
    /// half_w, half_h)`. For lines and arcs this is the shape's bbox, not
    /// the shape itself.
    rect: [f32; 4],
    /// Shape-dependent geometry.
    /// * Rect — per-corner radii `(tl, tr, br, bl)`.
    /// * Line — endpoints relative to center: `(p0.x, p0.y, p1.x, p1.y)`.
    /// * Arc  — `(radius, rotation, half_aperture, _)`.
    geom: [f32; 4],
    fill: [f32; 4],
    stroke: [f32; 4],
    /// `(border_width | half_thickness, shadow_blur, kind, _)`.
    params: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct ScreenUniforms {
    pub size: [f32; 2],
    pub _pad: [f32; 2],
}

/// Max shapes per frame. Overflow is dropped rather than panicking — a
/// dropped popup beats a crashed editor. Sized for the minimap, which emits
/// one rect per colored run per visible line and dominates the budget.
const MAX_INSTANCES: usize = 65536;
/// Shapes the GPU buffer starts with room for; it grows on demand.
const INITIAL_INSTANCES: usize = 4096;

const TRANSPARENT: [f32; 4] = [0.0; 4];

pub struct SolidQuadPipeline {
    pipeline: wgpu::RenderPipeline,
    device: wgpu::Device,
    instance_buf: FrameBuffer,
    uniform_buf: wgpu::Buffer,
    /// Last screen size written to `uniform_buf` (it only changes on resize).
    last_screen: [f32; 4],
    bind_group: wgpu::BindGroup,
    cpu: Vec<Instance>,
    /// Index of the first instance belonging to the "overlay" layer (drawn
    /// after all buffer text). 0 means no split — everything is pre-overlay.
    overlay_split: u32,
    layer_splits: Vec<u32>,
}

impl SolidQuadPipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui-shape-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui-shape-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The fragment stage reads the device scale for its AA ramp.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui-shape-layout"),
            bind_group_layouts: &[&bg_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui-shape-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x4, // rect
                        1 => Float32x4, // geom
                        2 => Float32x4, // fill
                        3 => Float32x4, // stroke
                        4 => Float32x4, // params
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
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let instance_buf = FrameBuffer::new(
            device,
            "ui-shape-instances",
            wgpu::BufferUsages::VERTEX,
            (std::mem::size_of::<Instance>() * INITIAL_INSTANCES) as u64,
        );

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui-shape-ubo"),
            size: std::mem::size_of::<ScreenUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-shape-bg"),
            layout: &bg_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        Self {
            pipeline,
            device: device.clone(),
            instance_buf,
            uniform_buf,
            last_screen: [0.0; 4],
            bind_group,
            cpu: Vec::with_capacity(INITIAL_INSTANCES),
            overlay_split: 0,
            layer_splits: Vec::new(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.cpu.clear();
        self.overlay_split = 0;
        self.layer_splits.clear();
    }

    /// Start a new z-layer: everything pushed from now on draws above all
    /// earlier layers' text as well as their shapes.
    pub fn mark_layer(&mut self) {
        self.layer_splits.push(self.cpu.len() as u32);
    }

    /// The pane cache (`pane_cache.rs`): shapes queued so far this frame,
    /// where layer `i` starts, a copy of some, and queueing copies again.
    pub fn len(&self) -> usize {
        self.cpu.len()
    }

    pub fn layer_start(&self, i: usize) -> usize {
        if i == 0 { 0 } else { self.layer_splits.get(i - 1).map_or(self.cpu.len(), |&s| s as usize) }
    }

    pub fn copy_range(&self, a: usize, b: usize) -> Vec<Instance> {
        self.cpu[a.min(self.cpu.len())..b.min(self.cpu.len())].to_vec()
    }

    pub fn extend_from(&mut self, v: &[Instance]) {
        let room = MAX_INSTANCES.saturating_sub(self.cpu.len());
        self.cpu.extend_from_slice(&v[..v.len().min(room)]);
    }

    /// Diagnostic: `(instances this frame, CPU capacity, GPU buffer bytes)`.
    pub fn mem_report(&self) -> (usize, usize, u64) {
        (self.cpu.len(), self.cpu.capacity(), self.instance_buf.capacity())
    }

    pub fn layer_count(&self) -> usize {
        self.layer_splits.len() + 1
    }

    /// Draw layer `i` (see `mark_layer`).
    pub fn record_layer<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, i: usize) {
        let total = self.cpu.len() as u32;
        let start = if i == 0 { 0 } else { self.layer_splits.get(i - 1).copied().unwrap_or(total) };
        let end = self.layer_splits.get(i).copied().unwrap_or(total);
        if end > start {
            self.draw_range(pass, start, end);
        }
    }

    /// Snapshot the current instance count as the boundary between the
    /// "below buffer text" layer and the "above buffer text" overlay layer.
    /// Subsequent pushes go into the overlay layer.
    pub fn mark_overlay_start(&mut self) {
        self.overlay_split = self.cpu.len() as u32;
    }

    fn push(&mut self, inst: Instance) {
        if self.cpu.len() < MAX_INSTANCES {
            self.cpu.push(inst);
        }
    }

    /// Queue a filled, square-cornered rectangle.
    pub fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        self.push_rrect(x, y, w, h, SHARP, color);
    }

    /// Queue a filled rectangle with per-corner radii.
    pub fn push_rrect(&mut self, x: f32, y: f32, w: f32, h: f32, radii: Radii, color: [f32; 4]) {
        self.push(Instance {
            rect: [x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5],
            geom: clamp_radii(radii, w, h),
            fill: color,
            stroke: TRANSPARENT,
            params: [0.0, 0.0, kind::RECT, 0.0],
        });
    }

    /// Queue a rectangle with an inset border. `fill` may be transparent to
    /// draw an outline only.
    pub fn push_rrect_border(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: Radii,
        fill: [f32; 4],
        stroke: [f32; 4],
        border_w: f32,
    ) {
        self.push(Instance {
            rect: [x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5],
            geom: clamp_radii(radii, w, h),
            fill,
            stroke,
            params: [border_w.max(0.0), 0.0, kind::RECT, 0.0],
        });
    }

    /// Queue a soft drop shadow for the given rect. Draw this *before* the
    /// surface it sits under. `blur` is the falloff radius in pixels; `spread`
    /// grows (or with a negative value shrinks) the shadow's footprint.
    pub fn push_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: Radii,
        blur: f32,
        spread: f32,
        color: [f32; 4],
    ) {
        let (w, h) = (w + spread * 2.0, h + spread * 2.0);
        let (x, y) = (x - spread, y - spread);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        self.push(Instance {
            rect: [x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5],
            geom: clamp_radii(radii, w, h),
            fill: color,
            stroke: TRANSPARENT,
            params: [0.0, blur.max(0.01), kind::RECT, 0.0],
        });
    }

    /// Queue a filled circle.
    pub fn push_circle(&mut self, cx: f32, cy: f32, r: f32, color: [f32; 4]) {
        self.push_rrect(cx - r, cy - r, r * 2.0, r * 2.0, all(r), color);
    }

    /// Queue a round-capped line segment of the given thickness. Any angle;
    /// anti-aliased.
    pub fn push_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: [f32; 4],
    ) {
        let ht = thickness * 0.5;
        let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        let (hw, hh) = ((x1 - x0).abs() * 0.5 + ht, (y1 - y0).abs() * 0.5 + ht);
        self.push(Instance {
            rect: [cx, cy, hw, hh],
            geom: [x0 - cx, y0 - cy, x1 - cx, y1 - cy],
            fill: color,
            stroke: TRANSPARENT,
            params: [ht, 0.0, kind::LINE, 0.0],
        });
    }

    /// Queue a full ring (unfilled circle) of the given stroke thickness.
    pub fn push_ring(&mut self, cx: f32, cy: f32, r: f32, thickness: f32, color: [f32; 4]) {
        self.push_arc(cx, cy, r, thickness, 0.0, std::f32::consts::PI, color);
    }

    /// Queue a partial ring. The arc is centered on the direction given by
    /// `rotation` (radians, 0 = straight down in screen space) and spans
    /// `half_aperture` radians to either side.
    pub fn push_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        thickness: f32,
        rotation: f32,
        half_aperture: f32,
        color: [f32; 4],
    ) {
        let ht = thickness * 0.5;
        let ext = r + ht;
        self.push(Instance {
            rect: [cx, cy, ext, ext],
            geom: [r, rotation, half_aperture, 0.0],
            fill: color,
            stroke: TRANSPARENT,
            params: [ht, 0.0, kind::ARC, 0.0],
        });
    }

    /// Push uniforms + instance data for the current frame.
    pub fn flush(&mut self, queue: &wgpu::Queue, screen: ScreenUniforms) {
        let key = [screen.size[0], screen.size[1], screen._pad[0], screen._pad[1]];
        if key != self.last_screen {
            self.last_screen = key;
            queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&screen));
        }
        self.instance_buf.write(&self.device, queue, bytemuck::cast_slice(&self.cpu));
    }

    /// Call once the frame's commands are submitted (see `FrameBuffer`).
    pub fn after_submit(&mut self) {
        self.instance_buf.after_submit();
    }

    fn draw_range<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, start: u32, end: u32) {
        if end <= start {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instance_buf.buffer().slice(..));
        pass.draw(0..6, start..end);
    }

    pub fn record<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        self.draw_range(pass, 0, self.cpu.len() as u32);
    }

    /// Draw only the pre-overlay range. If no split was set, draws all.
    pub fn record_pre_overlay<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let end = if self.overlay_split > 0 {
            self.overlay_split
        } else {
            self.cpu.len() as u32
        };
        self.draw_range(pass, 0, end);
    }

    /// Draw only the overlay range. No-op if `mark_overlay_start` was never
    /// called or nothing was pushed after it.
    pub fn record_overlay<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let total = self.cpu.len() as u32;
        if self.overlay_split == 0 || self.overlay_split >= total {
            return;
        }
        self.draw_range(pass, self.overlay_split, total);
    }
}

/// A corner radius larger than half the shorter side produces artifacts in the
/// SDF, so clamp each corner to what the box can actually accommodate.
fn clamp_radii(radii: Radii, w: f32, h: f32) -> Radii {
    let limit = (w.min(h) * 0.5).max(0.0);
    [
        radii[0].clamp(0.0, limit),
        radii[1].clamp(0.0, limit),
        radii[2].clamp(0.0, limit),
        radii[3].clamp(0.0, limit),
    ]
}

const SHADER: &str = r#"
struct Uniforms {
    screen_size: vec2<f32>,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

struct Inst {
    @location(0) rect: vec4<f32>,
    @location(1) geom: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) stroke: vec4<f32>,
    @location(4) params: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    // Fragment position relative to the shape's center, in pixels.
    @location(0) local: vec2<f32>,
    @location(1) @interpolate(flat) half_size: vec2<f32>,
    @location(2) @interpolate(flat) geom: vec4<f32>,
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) stroke: vec4<f32>,
    @location(5) @interpolate(flat) params: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, 1.0),
    );
    // Grow the quad so the shadow falloff and the 1px AA ramp both have room.
    let margin = inst.params.y + 1.5;
    let half = inst.rect.zw + vec2<f32>(margin, margin);
    let local = corners[vi] * half;
    let pos = inst.rect.xy + local;

    var out: VsOut;
    out.clip_pos = vec4<f32>(
        pos.x / u.screen_size.x * 2.0 - 1.0,
        1.0 - pos.y / u.screen_size.y * 2.0,
        0.0,
        1.0,
    );
    out.local = local;
    out.half_size = inst.rect.zw;
    out.geom = inst.geom;
    out.fill = inst.fill;
    out.stroke = inst.stroke;
    out.params = inst.params;
    return out;
}

// Signed distance to a box with independent corner radii.
fn sd_round_box(p: vec2<f32>, b: vec2<f32>, r: vec4<f32>) -> f32 {
    var radius: f32;
    if (p.x > 0.0) {
        if (p.y < 0.0) { radius = r.y; } else { radius = r.z; }
    } else {
        if (p.y < 0.0) { radius = r.x; } else { radius = r.w; }
    }
    let q = abs(p) - b + vec2<f32>(radius, radius);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - radius;
}

// Signed distance to the centerline of a segment.
fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let denom = max(dot(ba, ba), 1e-6);
    let h = clamp(dot(pa, ba) / denom, 0.0, 1.0);
    return length(pa - ba * h);
}

// Signed distance to an arc centered on +y, spanning +/- half-aperture.
// `sc` is (sin, cos) of the half-aperture; `ra` the arc radius.
fn sd_arc_centerline(p: vec2<f32>, sc: vec2<f32>, ra: f32) -> f32 {
    let q = vec2<f32>(abs(p.x), p.y);
    if (sc.y * q.x > sc.x * q.y) {
        return length(q - sc * ra);
    }
    return abs(length(q) - ra);
}


@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let shape = in.params.z;
    let thickness = in.params.x;
    let blur = in.params.y;

    var d: f32;
    if (shape < 0.5) {
        d = sd_round_box(in.local, in.half_size, in.geom);
    } else if (shape < 1.5) {
        d = sd_segment(in.local, in.geom.xy, in.geom.zw) - thickness;
    } else {
        // Rotate into the arc's frame, then offset by half the stroke width.
        let rot = in.geom.y;
        let cr = cos(rot);
        let sr = sin(rot);
        let p = vec2<f32>(in.local.x * cr - in.local.y * sr, in.local.x * sr + in.local.y * cr);
        let ap = in.geom.z;
        d = sd_arc_centerline(p, vec2<f32>(sin(ap), cos(ap)), in.geom.x) - thickness;
    }

    // Shadow: a soft ramp across the blur radius, no border, no hard edge.
    if (blur > 0.0) {
        let a = 1.0 - smoothstep(-blur, blur, d);
        return vec4<f32>(in.fill.rgb, in.fill.a * a);
    }

    // One-device-pixel analytic coverage from the distance field
    // (coordinates are logical; `_pad.x` is device pixels per unit).
    let dev = max(u._pad.x, 1.0);
    let coverage = clamp(0.5 - d * dev, 0.0, 1.0);
    if (coverage <= 0.0) {
        discard;
    }

    var color = in.fill;
    if (thickness > 0.0 && shape < 0.5) {
        // Inset border: `stroke` outside the inner edge, `fill` within it.
        let inner = clamp(0.5 - (d + thickness) * dev, 0.0, 1.0);
        color = mix(in.stroke, color, inner);
    }
    return vec4<f32>(color.rgb, color.a * coverage);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// WGSL is compiled at device-init time, so a syntax or type error in
    /// `SHADER` only surfaces as a runtime panic on startup. Validate it here
    /// instead.
    #[test]
    fn shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(SHADER).expect("shader must parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("shader must validate");
    }

    /// The vertex stage indexes a 6-entry corner array with `vertex_index`,
    /// so the draw call must issue exactly 6 vertices per instance.
    #[test]
    fn radii_are_clamped_to_the_box() {
        // A 10x4 box cannot host a radius above 2.
        assert_eq!(clamp_radii(all(50.0), 10.0, 4.0), [2.0; 4]);
        // Negative input is clamped away rather than inverting the SDF.
        assert_eq!(clamp_radii([-3.0, 0.0, 0.0, 0.0], 10.0, 10.0), [0.0; 4]);
        // Radii that already fit are left alone.
        assert_eq!(clamp_radii(top(4.0), 100.0, 30.0), [4.0, 4.0, 0.0, 0.0]);
    }
}
