//! GPU time per frame on wgpu, for the window's frame-time governor (patch 0156).
//!
//! Each frame is bracketed by two timestamps (an empty compute pass before its work and one after), resolved into a
//! ring of read-back buffers and read a frame or more later, without waiting on the GPU. Only adapters with
//! timestamp queries time their frames (Vulkan, Metal, Direct3D 12; WebGPU with `timestamp-query`); GL and WebGL2
//! report none, and their windows' governor keeps its tier. docs/material-cache.md.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

/// Frames the timer follows at once: a frame that finds every slot busy goes untimed.
const RING: usize = 3;
/// `resolve_query_set` writes at multiples of this.
const RESOLVE_STRIDE: u64 = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;

/// Where a slot of the ring is. Kept in an atomic, shared with its buffer's map callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Slot {
    /// Ready for a frame.
    Free = 0,
    /// A recorded frame resolves its timestamps into it.
    Resolved = 1,
    /// Submitted; its read-back buffer is being mapped.
    Mapping = 2,
    /// Mapped: the frame's timestamps can be read.
    Mapped = 3,
}

impl Slot {
    /// One row per state, by its number.
    const ALL: [Slot; 4] = [Slot::Free, Slot::Resolved, Slot::Mapping, Slot::Mapped];

    fn load(state: &AtomicU8) -> Slot {
        Self::ALL[usize::from(state.load(Ordering::Acquire)) % Self::ALL.len()]
    }
}

pub(super) struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: [wgpu::Buffer; RING],
    slots: Arc<[AtomicU8; RING]>,
    /// Nanoseconds per timestamp tick.
    period: f32,
    /// The slot of the frame being recorded.
    recording: Option<usize>,
}

impl GpuTimer {
    /// A timer, when the device has timestamp queries.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let readback = |_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_timer_readback"),
                size: 16,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu_timer_queries"),
                ty: wgpu::QueryType::Timestamp,
                count: 2 * RING as u32,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_timer_resolve"),
                size: RESOLVE_STRIDE * RING as u64,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            readback: std::array::from_fn(readback),
            slots: Arc::new(std::array::from_fn(|_| AtomicU8::new(Slot::Free as u8))),
            period: queue.get_timestamp_period(),
            recording: None,
        })
    }

    /// An empty compute pass that writes timestamp `index` at its beginning or its end.
    fn stamp(&self, encoder: &mut wgpu::CommandEncoder, index: u32, at_end: bool) {
        let index = Some(index);
        encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("gpu_timer_stamp"),
            timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                query_set: &self.queries,
                beginning_of_pass_write_index: index.filter(|_| !at_end),
                end_of_pass_write_index: index.filter(|_| at_end),
            }),
        });
    }

    /// Starts timing the frame `encoder` records, when a slot is free.
    pub fn begin(&mut self, encoder: &mut wgpu::CommandEncoder) {
        self.recording = (0..RING).find(|&slot| Slot::load(&self.slots[slot]) == Slot::Free);
        if let Some(slot) = self.recording {
            self.stamp(encoder, 2 * slot as u32, false);
        }
    }

    /// Ends timing the frame: its second timestamp, resolved into its slot's read-back buffer.
    pub fn end(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(slot) = self.recording.take() else {
            return;
        };
        let first = 2 * slot as u32;
        self.stamp(encoder, first + 1, true);
        let offset = RESOLVE_STRIDE * slot as u64;
        encoder.resolve_query_set(&self.queries, first..first + 2, &self.resolve, offset);
        encoder.copy_buffer_to_buffer(&self.resolve, offset, &self.readback[slot], 0, 16);
        self.slots[slot].store(Slot::Resolved as u8, Ordering::Release);
    }

    /// After the frame's submission: maps the read-back buffers it resolved into.
    pub fn submitted(&self) {
        for slot in 0..RING {
            if Slot::load(&self.slots[slot]) != Slot::Resolved {
                continue;
            }
            self.slots[slot].store(Slot::Mapping as u8, Ordering::Release);
            let slots = self.slots.clone();
            self.readback[slot]
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    let state = match result {
                        Ok(()) => Slot::Mapped,
                        Err(_) => Slot::Free,
                    };
                    slots[slot].store(state as u8, Ordering::Release);
                });
        }
    }

    /// The GPU time of the slowest frame finished since the last call; frees every slot it reads.
    pub fn take(&self) -> Option<Duration> {
        let mut slowest = None;
        for slot in 0..RING {
            if Slot::load(&self.slots[slot]) != Slot::Mapped {
                continue;
            }
            let ticks = self.readback[slot]
                .slice(..)
                .get_mapped_range()
                .ok()
                .and_then(|bytes| {
                    let stamp = |at: usize| {
                        bytes
                            .get(at..at + 8)
                            .and_then(|word| word.try_into().ok())
                            .map(u64::from_le_bytes)
                    };
                    stamp(8)?.checked_sub(stamp(0)?)
                });
            self.readback[slot].unmap();
            self.slots[slot].store(Slot::Free as u8, Ordering::Release);
            let time = ticks
                .map(|ticks| Duration::from_nanos((ticks as f64 * f64::from(self.period)) as u64));
            slowest = slowest.max(time);
        }
        slowest
    }
}
