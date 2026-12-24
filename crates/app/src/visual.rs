//! Offscreen render harness for the shape pipeline.
//!
//! The UI is drawn by hand on the GPU, so a WGSL mistake shows up as a wrong
//! *picture*, not a failed compile. This module renders a swatch board of every
//! primitive and every icon into an offscreen texture, asserts the pixels that
//! define each shape's contract, and — when `IDE2_VISUAL_OUT` is set — writes
//! the frame to a PNG so it can be inspected by eye.
//!
//! Run just this check with:
//! `IDE2_VISUAL_OUT=/tmp/ui.png cargo test -p ide-app --bins visual`

use crate::icons;
use crate::quad::{self, ScreenUniforms, SolidQuadPipeline};
use crate::theme::{radius, Theme};

const W: u32 = 900;
const H: u32 = 620;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// The board clears to a mid-tone rather than black. Shadows are black with
/// partial alpha, so on a black ground they are invisible and untestable.
const BG: u8 = 0x99;

/// A rendered frame plus the row stride needed to index it.
struct Frame {
    pixels: Vec<u8>,
    stride: usize,
}

impl Frame {
    /// sRGB RGBA bytes at (x, y).
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let o = y as usize * self.stride + x as usize * 4;
        [
            self.pixels[o],
            self.pixels[o + 1],
            self.pixels[o + 2],
            self.pixels[o + 3],
        ]
    }

    /// True when the pixel is within `tol` of `want` on every RGB channel.
    fn near(&self, x: u32, y: u32, want: [u8; 3], tol: i32) -> bool {
        let p = self.at(x, y);
        (0..3).all(|i| (p[i] as i32 - want[i] as i32).abs() <= tol)
    }
}

/// Build the swatch board. Returns the shapes' key coordinates so the test can
/// assert against them without duplicating the layout math.
struct Layout {
    /// Filled rounded rect: (x, y, w, h, radius).
    card: (f32, f32, f32, f32, f32),
    /// Diagonal line: (x0, y0, x1, y1, thickness).
    line: (f32, f32, f32, f32, f32),
    /// Ring: (cx, cy, r, thickness).
    ring: (f32, f32, f32, f32),
}

fn draw_board(q: &mut SolidQuadPipeline, th: &Theme) -> Layout {
    let layout = Layout {
        card: (40.0, 40.0, 240.0, 120.0, radius::LG),
        line: (360.0, 50.0, 480.0, 150.0, 6.0),
        ring: (600.0, 100.0, 45.0, 8.0),
    };

    // Row 1 — the three shape families, drawn large enough to sample safely.
    let (cx, cy, cw, ch, cr) = layout.card;
    q.push_shadow(cx, cy + 6.0, cw, ch, quad::all(cr), 18.0, -4.0, th.shadow);
    q.push_rrect(cx, cy, cw, ch, quad::all(cr), th.accent);

    let (lx0, ly0, lx1, ly1, lt) = layout.line;
    q.push_line(lx0, ly0, lx1, ly1, lt, th.git_added);

    let (rx, ry, rr, rt) = layout.ring;
    q.push_ring(rx, ry, rr, rt, th.warning);

    // Row 2 — corner-radius and border variations.
    let y2 = 200.0;
    q.push_rrect(40.0, y2, 100.0, 60.0, quad::SHARP, th.bg_overlay);
    q.push_rrect(160.0, y2, 100.0, 60.0, quad::top(14.0), th.bg_overlay);
    q.push_rrect(280.0, y2, 100.0, 60.0, quad::all(radius::FULL), th.bg_overlay);
    q.push_rrect_border(
        400.0,
        y2,
        100.0,
        60.0,
        quad::all(radius::MD),
        [0.0; 4],
        th.border_focus,
        2.0,
    );
    q.push_rrect_border(
        520.0,
        y2,
        100.0,
        60.0,
        quad::all(radius::MD),
        th.bg_overlay,
        th.error,
        3.0,
    );
    // Elevation ramp.
    for (i, (blur, spread, dy)) in [
        crate::theme::elevation::LOW,
        crate::theme::elevation::MED,
        crate::theme::elevation::HIGH,
    ]
    .iter()
    .enumerate()
    {
        let x = 640.0 + i as f32 * 84.0;
        q.push_shadow(x, y2 + dy, 64.0, 60.0, quad::all(radius::MD), *blur, *spread, th.shadow);
        q.push_rrect(x, y2, 64.0, 60.0, quad::all(radius::MD), th.bg_overlay);
    }

    // Rows 3+ — the whole icon set, at two sizes, on a grid.
    let all = icons::ALL_ICONS;
    let cols = 16;
    for (i, (_name, icon)) in all.iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let x = 40.0 + col as f32 * 52.0;
        let y = 310.0 + row as f32 * 64.0;
        icon.draw(q, x, y, 24.0, th.fg_text);
        icon.draw(q, x + 26.0, y + 6.0, 14.0, th.accent);
    }
    layout
}

/// Render the board headlessly. `None` when the machine has no usable adapter.
fn render() -> Option<(Frame, Layout)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("visual-test device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("visual-test target"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    let th = Theme::dark();
    let mut pipeline = SolidQuadPipeline::new(&device, FORMAT);
    pipeline.begin_frame();
    let layout = draw_board(&mut pipeline, &th);
    pipeline.flush(
        &queue,
        ScreenUniforms {
            size: [W as f32, H as f32],
            _pad: [0.0, 0.0],
        },
    );

    // Row pitch must be a multiple of 256 for texture-to-buffer copies.
    let stride = (W as usize * 4).next_multiple_of(256);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("visual-test readback"),
        size: (stride * H as usize) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("visual-test encoder"),
    });
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("visual-test pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear({
                        // Non-sRGB target: values are written as given.
                        let v = BG as f64 / 255.0;
                        wgpu::Color { r: v, g: v, b: v, a: 1.0 }
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pipeline.record(&mut pass);
    }
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride as u32),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(wgpu::PollType::Wait).ok()?;
    rx.recv().ok()?.ok()?;
    let pixels = slice.get_mapped_range().to_vec();
    drop(slice);
    readback.unmap();

    Some((Frame { pixels, stride }, layout))
}

/// Write the frame as a PNG, stripping the copy alignment padding.
fn write_png(frame: &Frame, path: &str) {
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), W, H);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    let mut tight = Vec::with_capacity(W as usize * H as usize * 4);
    for y in 0..H as usize {
        let start = y * frame.stride;
        tight.extend_from_slice(&frame.pixels[start..start + W as usize * 4]);
    }
    writer.write_image_data(&tight).expect("png data");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb8(c: [f32; 4]) -> [u8; 3] {
        [
            (c[0] * 255.0).round() as u8,
            (c[1] * 255.0).round() as u8,
            (c[2] * 255.0).round() as u8,
        ]
    }

    /// Renders every primitive and asserts the pixels that define each shape:
    /// fills land inside, rounding removes corners, strokes are hollow, and
    /// shadows fall off rather than forming a hard edge.
    #[test]
    fn primitives_rasterize_correctly() {
        let Some((frame, layout)) = render() else {
            eprintln!("no wgpu adapter available; skipping visual check");
            return;
        };
        if let Ok(path) = std::env::var("IDE2_VISUAL_OUT") {
            write_png(&frame, &path);
            eprintln!("wrote {path}");
        }

        let th = Theme::dark();
        // Antialiasing and the sRGB round-trip both introduce a little drift.
        const TOL: i32 = 4;

        // 1. A filled rounded rect covers its own center.
        let (x, y, w, h, r) = layout.card;
        let (mid_x, mid_y) = ((x + w * 0.5) as u32, (y + h * 0.5) as u32);
        assert!(
            frame.near(mid_x, mid_y, srgb8(th.accent), TOL),
            "card center should be the fill color, got {:?}",
            frame.at(mid_x, mid_y)
        );

        // 2. Rounding actually removes the corner: the extreme corner pixel is
        // outside the shape, so it stays background.
        assert!(
            frame.near(x as u32, y as u32, [BG; 3], TOL),
            "radius {r} should clip the corner to background, got {:?}",
            frame.at(x as u32, y as u32)
        );
        // ...while a pixel inset past the radius is inside.
        let inset = (r + 4.0) as u32;
        assert!(
            frame.near(x as u32 + inset, y as u32 + inset, srgb8(th.accent), TOL),
            "inside the corner arc should be filled"
        );

        // 3. A diagonal line is opaque along its centerline.
        let (lx0, ly0, lx1, ly1, _) = layout.line;
        let lm = (((lx0 + lx1) * 0.5) as u32, ((ly0 + ly1) * 0.5) as u32);
        assert!(
            frame.near(lm.0, lm.1, srgb8(th.git_added), TOL),
            "line midpoint should be the stroke color, got {:?}",
            frame.at(lm.0, lm.1)
        );
        // A point well off the segment is untouched.
        assert!(
            frame.near(lm.0 + 40, lm.1, [BG; 3], TOL),
            "outside the line should be background, got {:?}",
            frame.at(lm.0 + 40, lm.1)
        );

        // 4. A ring is hollow at its center and painted on its circumference.
        let (rx, ry, rr, _) = layout.ring;
        assert!(
            frame.near(rx as u32, ry as u32, [BG; 3], TOL),
            "ring interior should be empty, got {:?}",
            frame.at(rx as u32, ry as u32)
        );
        assert!(
            frame.near((rx + rr) as u32, ry as u32, srgb8(th.warning), TOL),
            "ring circumference should be the stroke color, got {:?}",
            frame.at((rx + rr) as u32, ry as u32)
        );

        // 5. A shadow ramps rather than forming a hard edge: just past the
        // card's bottom edge it must darken the ground without reaching black,
        // and further out it must fade back to the ground.
        let near_shadow = frame.at(mid_x, (y + h) as u32 + 6);
        assert!(
            near_shadow[0] < BG - 8,
            "shadow should darken the ground below the card, got {near_shadow:?}"
        );
        assert!(
            near_shadow[0] > 8,
            "shadow should be partial, not opaque black, got {near_shadow:?}"
        );
        // Sampled in the clear band between the card and the next swatch row,
        // past the blur radius, so only the ground should remain.
        let fade_y = (y + h) as u32 + 26;
        assert!(
            frame.near(mid_x, fade_y, [BG; 3], 6),
            "shadow should fade back to the ground, got {:?}",
            frame.at(mid_x, fade_y)
        );
    }
}
