//! GPU time per frame on Direct3D 11, for the window's frame-time governor (patch 0156): timestamp queries around
//! each frame's work in a ring of three, read a frame or more later without waiting on the GPU
//! (`D3D11_ASYNC_GETDATA_DONOTFLUSH`). docs/material-cache.md.

use std::cell::Cell;
use std::time::Duration;

use super::*;

/// Frames the timer follows at once: a frame that finds its slot still pending goes untimed.
const RING: usize = 3;

/// The queries of one timed frame.
struct Frame {
    disjoint: ID3D11Query,
    start: ID3D11Query,
    end: ID3D11Query,
    /// Ended, not read yet.
    pending: Cell<bool>,
}

pub(super) struct GpuTimer {
    ring: [Frame; RING],
    /// The slot the next frame takes.
    next: Cell<usize>,
    /// The slot of the frame being recorded.
    recording: Cell<Option<usize>>,
}

impl GpuTimer {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let query = |kind| -> Result<ID3D11Query> {
            let mut query = None;
            // SAFETY: the device is live; the descriptor and the out-pointer outlive the call.
            unsafe {
                device.CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: kind,
                        MiscFlags: 0,
                    },
                    Some(&mut query),
                )?
            };
            query.context("creating a timestamp query")
        };
        let frame = || -> Result<Frame> {
            Ok(Frame {
                disjoint: query(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
                start: query(D3D11_QUERY_TIMESTAMP)?,
                end: query(D3D11_QUERY_TIMESTAMP)?,
                pending: Cell::new(false),
            })
        };
        Ok(Self {
            ring: [frame()?, frame()?, frame()?],
            next: Cell::new(0),
            recording: Cell::new(None),
        })
    }

    /// Starts timing the frame about to be drawn, unless its slot still waits to be read.
    pub(super) fn begin(&self, context: &ID3D11DeviceContext) {
        let slot = self.next.get();
        let frame = &self.ring[slot];
        if frame.pending.get() {
            return;
        }
        // SAFETY: the context and this slot's queries are live; the slot isn't pending, so its queries are free.
        unsafe {
            context.Begin(&frame.disjoint);
            context.End(&frame.start);
        }
        self.recording.set(Some(slot));
    }

    /// Ends timing the frame drawn since [`GpuTimer::begin`].
    pub(super) fn end(&self, context: &ID3D11DeviceContext) {
        let Some(slot) = self.recording.take() else {
            return;
        };
        let frame = &self.ring[slot];
        // SAFETY: the context and the queries `begin` started are live.
        unsafe {
            context.End(&frame.end);
            context.End(&frame.disjoint);
        }
        frame.pending.set(true);
        self.next.set((slot + 1) % RING);
    }

    /// The GPU time of the slowest frame finished since the last call; frees every slot it reads.
    pub(super) fn take(&self, context: &ID3D11DeviceContext) -> Option<Duration> {
        let mut slowest = None;
        for frame in self.ring.iter().filter(|frame| frame.pending.get()) {
            let read =
                |query| query_data::<u64>(context, query, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32);
            let disjoint = query_data::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(
                context,
                &frame.disjoint,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            );
            let (Ok(Some(disjoint)), Ok(Some(start)), Ok(Some(end))) =
                (disjoint, read(&frame.start), read(&frame.end))
            else {
                continue;
            };
            frame.pending.set(false);
            let time = (!disjoint.Disjoint.as_bool() && disjoint.Frequency > 0).then(|| {
                Duration::from_secs_f64(
                    end.saturating_sub(start) as f64 / disjoint.Frequency as f64,
                )
            });
            slowest = slowest.max(time);
        }
        slowest
    }
}

/// A query's data, or `None` while the GPU hasn't produced it. `GetData` returns `S_FALSE` until then, which the
/// `windows` crate's wrapper reports as success, so this calls the method through its vtable for the raw `HRESULT`.
pub(super) fn query_data<T: Default>(
    context: &ID3D11DeviceContext,
    query: &ID3D11Query,
    flags: u32,
) -> Result<Option<T>> {
    let mut data = T::default();
    // SAFETY: `data` is a live `T` of the size passed, the layout the query kind returns; both interfaces are live.
    let result = unsafe {
        (Interface::vtable(context).GetData)(
            Interface::as_raw(context),
            Interface::as_raw(query),
            (&mut data as *mut T).cast(),
            std::mem::size_of::<T>() as u32,
            flags,
        )
    };
    result.ok()?;
    Ok((result == windows::Win32::Foundation::S_OK).then_some(data))
}
