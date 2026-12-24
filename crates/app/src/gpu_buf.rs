//! A GPU buffer the CPU rewrites every frame.
//!
//! `Queue::write_buffer` is the obvious way to do that, but wgpu implements
//! it as "allocate a staging buffer, blit it across, free it". On Metal that
//! per-frame allocation churn makes the driver hold on to tens of megabytes
//! of pooled memory for the life of the process (measured: +44 MB for three
//! small uploads a frame). `FrameBuffer` instead keeps one CPU-visible buffer
//! and maps it between frames, so an upload is a `memcpy` and nothing else.
//!
//! The cycle is: `write` (copy + unmap) → draw + submit → `after_submit`
//! (ask for the mapping back). The mapping resolves as soon as the GPU has
//! finished the frame that used the buffer, long before the next one starts.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const UNMAPPED: u8 = 0;
const PENDING: u8 = 1;
const MAPPED: u8 = 2;

pub struct FrameBuffer {
    buffer: wgpu::Buffer,
    capacity: u64,
    usage: wgpu::BufferUsages,
    label: &'static str,
    /// The device allows `MAP_WRITE` on vertex buffers. Without it we fall
    /// back to `write_buffer`.
    mappable: bool,
    state: Arc<AtomicU8>,
}

impl FrameBuffer {
    /// `usage` is what the buffer is drawn with (`VERTEX`, …); the mapping /
    /// copy usage is added here.
    pub fn new(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages, initial_bytes: u64) -> Self {
        let mappable = device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
        let capacity = align(initial_bytes.max(256));
        let (buffer, state) = Self::create(device, label, usage, capacity, mappable);
        Self { buffer, capacity, usage, label, mappable, state }
    }

    fn create(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages, capacity: u64, mappable: bool) -> (wgpu::Buffer, Arc<AtomicU8>) {
        let extra = if mappable { wgpu::BufferUsages::MAP_WRITE } else { wgpu::BufferUsages::COPY_DST };
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: capacity,
            usage: usage | extra,
            // Mappable buffers start out mapped, ready for the first write.
            mapped_at_creation: mappable,
        });
        (buffer, Arc::new(AtomicU8::new(if mappable { MAPPED } else { UNMAPPED })))
    }

    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    /// Bytes the buffer can hold without reallocating.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Replace the contents with `data`, growing if needed. Call exactly once
    /// per frame, before the buffer is drawn from — it also releases the
    /// mapping, which a submit requires.
    pub fn write(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8]) {
        let need = data.len() as u64;
        if need > self.capacity {
            // Dropping a mapped buffer is fine; wgpu unmaps it.
            self.capacity = align(need.next_power_of_two());
            (self.buffer, self.state) = Self::create(device, self.label, self.usage, self.capacity, self.mappable);
        }
        if !self.mappable {
            if !data.is_empty() {
                queue.write_buffer(&self.buffer, 0, data);
            }
            return;
        }
        if self.state.load(Ordering::Acquire) == PENDING {
            // The previous frame's GPU work is normally long finished; let
            // wgpu notice, and only block if it truly hasn't.
            let _ = device.poll(wgpu::PollType::Poll);
            if self.state.load(Ordering::Acquire) == PENDING {
                let _ = device.poll(wgpu::PollType::Wait);
            }
        }
        if self.state.load(Ordering::Acquire) != MAPPED {
            // Mapping failed or was never requested: start over with a
            // fresh, mapped buffer rather than stall.
            (self.buffer, self.state) = Self::create(device, self.label, self.usage, self.capacity, true);
        }
        if !data.is_empty() {
            let len = align(need).min(self.capacity);
            let mut view = self.buffer.slice(..len).get_mapped_range_mut();
            view[..data.len()].copy_from_slice(data);
        }
        self.buffer.unmap();
        self.state.store(UNMAPPED, Ordering::Release);
    }

    /// Call after the frame's last submit that draws from this buffer.
    pub fn after_submit(&mut self) {
        if !self.mappable || self.state.load(Ordering::Acquire) != UNMAPPED {
            return;
        }
        self.state.store(PENDING, Ordering::Release);
        let state = self.state.clone();
        self.buffer.slice(..).map_async(wgpu::MapMode::Write, move |r| {
            state.store(if r.is_ok() { MAPPED } else { UNMAPPED }, Ordering::Release);
        });
    }
}

/// Mapped ranges must be multiples of 8 bytes (and 4 for the buffer size).
fn align(n: u64) -> u64 {
    n.div_ceil(8) * 8
}
