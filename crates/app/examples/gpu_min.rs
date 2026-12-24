// Minimal wgpu + winit program: what does Metal cost per frame, with nothing of ours in it?
// MODE=clear | buf (write_buffer each frame) | tex (write_texture each frame) | map (mapped buffer each frame)
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    buf: wgpu::Buffer,
    stage: wgpu::Buffer,
    tex: wgpu::Texture,
    frames: u32,
}
struct App {
    gpu: Option<Gpu>,
    next: Instant,
    mode: String,
    period: u64,
    stop_after: u32,
}
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let window = Arc::new(el.create_window(Window::default_attributes().with_inner_size(winit::dpi::PhysicalSize::new(std::env::var("W").ok().and_then(|v| v.parse().ok()).unwrap_or(1920u32), std::env::var("H").ok().and_then(|v| v.parse().ok()).unwrap_or(1080u32))).with_active(false)).unwrap());
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance.create_surface(window.clone()).unwrap();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::LowPower, compatible_surface: Some(&surface), force_fallback_adapter: false })).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: None, required_features: adapter.features() & wgpu::Features::MAPPABLE_PRIMARY_BUFFERS, required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()), memory_hints: wgpu::MemoryHints::Performance, trace: wgpu::Trace::Off })).unwrap();
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let config = wgpu::SurfaceConfiguration { usage: wgpu::TextureUsages::RENDER_ATTACHMENT, format: wgpu::TextureFormat::Bgra8Unorm, width: size.width, height: size.height, present_mode: wgpu::PresentMode::AutoVsync, alpha_mode: caps.alpha_modes[0], view_formats: vec![], desired_maximum_frame_latency: 1 };
        surface.configure(&device, &config);
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let stage = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 4096, usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: true });
        stage.unmap();
        let tex = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 2048, height: 2048, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::R8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] });
        self.gpu = Some(Gpu { window, surface, device, queue, buf, stage, tex, frames: 0 });
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => {
                let Some(g) = self.gpu.as_mut() else { return };
                if self.stop_after > 0 && g.frames >= self.stop_after {
                    return;
                }
                g.frames += 1;
                match self.mode.as_str() {
                    "buf" => g.queue.write_buffer(&g.buf, 0, &[g.frames as u8; 64]),
                    "tex" => {
                        let n = std::env::var("N").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
                        for k in 0..n {
                            g.queue.write_texture(
                                wgpu::TexelCopyTextureInfo { texture: &g.tex, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: k * 20, z: 0 }, aspect: wgpu::TextureAspect::All },
                                &[7u8; 64 * 16],
                                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64), rows_per_image: Some(16) },
                                wgpu::Extent3d { width: 64, height: 16, depth_or_array_layers: 1 },
                            );
                        }
                    }
                    _ => {}
                }
                let frame = g.surface.get_current_texture().unwrap();
                let view = frame.texture.create_view(&Default::default());
                let mut enc = g.device.create_command_encoder(&Default::default());
                match self.mode.as_str() {
                    "copy" => enc.copy_buffer_to_buffer(&g.stage, 0, &g.buf, 0, 64),
                    "copytex" => enc.copy_buffer_to_texture(
                        wgpu::TexelCopyBufferInfo { buffer: &g.stage, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(16) } },
                        wgpu::TexelCopyTextureInfo { texture: &g.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        wgpu::Extent3d { width: 64, height: 16, depth_or_array_layers: 1 },
                    ),
                    _ => {}
                }
                {
                    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: None,
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.1, g: 0.1, b: (g.frames % 2) as f64 * 0.2, a: 1.0 }), store: wgpu::StoreOp::Store } })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                }
                g.queue.submit(Some(enc.finish()));
                frame.present();
            }
            _ => {}
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        if now >= self.next {
            self.next = now + Duration::from_millis(self.period);
            if let Some(g) = &self.gpu {
                g.window.request_redraw();
            }
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}
fn main() {
    use winit::platform::macos::EventLoopBuilderExtMacOS;
    let el = EventLoop::builder().with_activate_ignoring_other_apps(false).build().unwrap();
    let mut app = App {
        gpu: None,
        next: Instant::now(),
        mode: std::env::var("MODE").unwrap_or_else(|_| "clear".into()),
        period: std::env::var("PERIOD").ok().and_then(|v| v.parse().ok()).unwrap_or(400),
        stop_after: std::env::var("STOP").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
    };
    el.run_app(&mut app).unwrap();
}
