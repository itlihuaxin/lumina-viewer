use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};

/// Global memory & concurrency limits separating resident cache, single-image peak,
/// in-flight decode tasks, and speculative background prefetching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeBudget {
    /// Maximum resident pixel bytes allowed for a single decoded image (all frames combined).
    pub max_single_image_bytes: usize,
    /// Hard ceiling for uncompressed source pixels before downsampling (prevents decode-time OOM).
    pub max_decode_peak_bytes: usize,
    /// Maximum total resident pixel bytes inside the LRU `ImageCache`.
    pub max_cache_bytes: usize,
    /// Maximum number of entries in `ImageCache`.
    pub max_cache_entries: usize,
    /// Maximum aggregate pixel bytes reserved across all active in-flight decode tasks.
    pub max_inflight_bytes: usize,
    /// Maximum concurrent background decodes (foreground + prefetch combined).
    pub max_concurrent_decodes: usize,
    /// Maximum concurrent background prefetch tasks.
    pub max_concurrent_prefetches: usize,
    /// Single-entry cap for background prefetches (larger files skip prefetch and load on demand).
    pub max_prefetch_entry_bytes: usize,
    /// Soft byte budget for resident OpenGL GPU textures (estimated via `TextureHandle::byte_size()`).
    pub max_gpu_texture_bytes: usize,
    /// Maximum frames retained concurrently in GPU VRAM for a single animated image.
    pub max_animated_gpu_frames: usize,
    /// Maximum aggregate bytes of prepared `ColorImage` buffers waiting to upload to GPU.
    pub max_pending_upload_bytes: usize,
    /// Maximum safe GPU texture edge supported across desktop OpenGL/D3D backends (16384 px).
    pub max_texture_edge: u32,
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self {
            max_single_image_bytes: 128 * 1024 * 1024,
            max_decode_peak_bytes: 512 * 1024 * 1024,
            max_cache_bytes: 256 * 1024 * 1024,
            max_cache_entries: 10,
            max_inflight_bytes: 192 * 1024 * 1024,
            max_concurrent_decodes: 2,
            max_concurrent_prefetches: 1,
            max_prefetch_entry_bytes: 48 * 1024 * 1024,
            max_gpu_texture_bytes: 128 * 1024 * 1024,
            max_animated_gpu_frames: 4,
            max_pending_upload_bytes: 64 * 1024 * 1024,
            max_texture_edge: 16384,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeRole {
    Foreground,
    Prefetch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetReject {
    ConcurrencyLimit,
    PrefetchLimit,
    SingleEntryTooLarge,
    InflightBytesExceeded,
}

#[derive(Debug, Default)]
struct InflightInner {
    active_count: usize,
    prefetch_count: usize,
    active_bytes: usize,
    peak_bytes: usize,
    peak_count: usize,
    next_waiter_id: u64,
    waiters: Vec<(u64, Waker)>,
}

struct InflightShared {
    inner: Mutex<InflightInner>,
    condvar: Condvar,
}

impl InflightShared {
    fn wake_waiters_and_notify(&self, waiters: Vec<(u64, Waker)>) {
        self.condvar.notify_all();
        for (_, w) in waiters {
            w.wake();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub struct InflightSnapshot {
    pub active_count: usize,
    pub prefetch_count: usize,
    pub active_bytes: usize,
    pub peak_bytes: usize,
    pub peak_count: usize,
}

/// Thread-safe in-flight decode reservation tracker. Permits release automatically on `Drop`
/// (covering normal completion, decode errors, and task cancellation) and immediately wake both
/// async foreground waiters and blocking threads (e.g. startup preload).
#[derive(Clone)]
pub struct InflightBudget {
    budget: DecodeBudget,
    shared: Arc<InflightShared>,
}

impl InflightBudget {
    pub fn new(budget: DecodeBudget) -> Self {
        Self {
            budget,
            shared: Arc::new(InflightShared {
                inner: Mutex::new(InflightInner::default()),
                condvar: Condvar::new(),
            }),
        }
    }

    pub fn config(&self) -> DecodeBudget {
        self.budget
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> InflightSnapshot {
        let g = self.shared.inner.lock().unwrap();
        InflightSnapshot {
            active_count: g.active_count,
            prefetch_count: g.prefetch_count,
            active_bytes: g.active_bytes,
            peak_bytes: g.peak_bytes,
            peak_count: g.peak_count,
        }
    }

    fn try_acquire_locked(
        &self,
        g: &mut InflightInner,
        role: DecodeRole,
        estimated_bytes: usize,
    ) -> Result<BudgetPermit, BudgetReject> {
        match role {
            DecodeRole::Prefetch => {
                if estimated_bytes > self.budget.max_prefetch_entry_bytes {
                    return Err(BudgetReject::SingleEntryTooLarge);
                }
                if g.prefetch_count >= self.budget.max_concurrent_prefetches {
                    return Err(BudgetReject::PrefetchLimit);
                }
                if g.active_count >= self.budget.max_concurrent_decodes {
                    return Err(BudgetReject::ConcurrencyLimit);
                }
                if g.active_bytes.saturating_add(estimated_bytes) > self.budget.max_inflight_bytes {
                    return Err(BudgetReject::InflightBytesExceeded);
                }
                g.prefetch_count += 1;
            }
            DecodeRole::Foreground => {
                // Allow a lone foreground request to run even if its single-image estimate equals
                // max_single_image_bytes, while strictly enforcing concurrency & aggregate limits
                // whenever any other decode task is currently active.
                if g.active_count >= self.budget.max_concurrent_decodes && g.active_count > 0 {
                    return Err(BudgetReject::ConcurrencyLimit);
                }
                if g.active_count > 0
                    && g.active_bytes.saturating_add(estimated_bytes)
                        > self.budget.max_inflight_bytes
                {
                    return Err(BudgetReject::InflightBytesExceeded);
                }
            }
        }

        g.active_count += 1;
        g.active_bytes = g.active_bytes.saturating_add(estimated_bytes);
        g.peak_bytes = g.peak_bytes.max(g.active_bytes);
        g.peak_count = g.peak_count.max(g.active_count);

        Ok(BudgetPermit {
            shared: self.shared.clone(),
            role,
            reserved_bytes: estimated_bytes,
        })
    }

    pub fn try_acquire(
        &self,
        role: DecodeRole,
        estimated_bytes: usize,
    ) -> Result<BudgetPermit, BudgetReject> {
        let mut g = self.shared.inner.lock().unwrap();
        self.try_acquire_locked(&mut g, role, estimated_bytes)
    }

    /// Blocking admission for dedicated OS threads (e.g., T=0ms startup preload).
    /// Foreground blocks until a real permit is acquired; Prefetch never blocks.
    pub fn acquire_blocking(
        &self,
        role: DecodeRole,
        estimated_bytes: usize,
    ) -> Result<BudgetPermit, BudgetReject> {
        let mut g = self.shared.inner.lock().unwrap();
        loop {
            match self.try_acquire_locked(&mut g, role, estimated_bytes) {
                Ok(permit) => return Ok(permit),
                Err(err) if role == DecodeRole::Prefetch => return Err(err),
                Err(_) => {
                    g = self.shared.condvar.wait(g).unwrap();
                }
            }
        }
    }

    /// Attempts to acquire a foreground permit; on rejection, registers/updates `waker` under
    /// the same lock so no wakeup between rejection and waiting can ever be lost.
    pub fn try_acquire_foreground_or_wait(
        &self,
        estimated_bytes: usize,
        waiter_id: &mut Option<u64>,
        waker: &Waker,
    ) -> Result<BudgetPermit, BudgetReject> {
        let mut g = self.shared.inner.lock().unwrap();
        match self.try_acquire_locked(&mut g, DecodeRole::Foreground, estimated_bytes) {
            Ok(permit) => {
                if let Some(id) = waiter_id.take() {
                    g.waiters.retain(|(wid, _)| *wid != id);
                }
                Ok(permit)
            }
            Err(err) => {
                if let Some(id) = *waiter_id {
                    if let Some((_, slot)) = g.waiters.iter_mut().find(|(wid, _)| *wid == id) {
                        *slot = waker.clone();
                    } else {
                        g.waiters.push((id, waker.clone()));
                    }
                } else {
                    g.next_waiter_id = g.next_waiter_id.wrapping_add(1).max(1);
                    let id = g.next_waiter_id;
                    *waiter_id = Some(id);
                    g.waiters.push((id, waker.clone()));
                }
                Err(err)
            }
        }
    }

    pub fn unregister_waiter(&self, waiter_id: u64) {
        let mut g = self.shared.inner.lock().unwrap();
        g.waiters.retain(|(wid, _)| *wid != waiter_id);
    }

    /// Async event-driven foreground permit acquisition. Dropping the returned future cancels
    /// waiting cleanly without leaking wakers or entering the decoder.
    pub fn acquire_foreground_async(&self, estimated_bytes: usize) -> AcquirePermitFuture {
        AcquirePermitFuture {
            budget: self.clone(),
            estimated_bytes,
            waiter_id: None,
        }
    }
}

pub struct AcquirePermitFuture {
    budget: InflightBudget,
    estimated_bytes: usize,
    waiter_id: Option<u64>,
}

impl Future for AcquirePermitFuture {
    type Output = BudgetPermit;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();
        match this.budget.try_acquire_foreground_or_wait(
            this.estimated_bytes,
            &mut this.waiter_id,
            cx.waker(),
        ) {
            Ok(permit) => Poll::Ready(permit),
            Err(_) => Poll::Pending,
        }
    }
}

impl Drop for AcquirePermitFuture {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            self.budget.unregister_waiter(id);
        }
    }
}

pub struct BudgetPermit {
    shared: Arc<InflightShared>,
    role: DecodeRole,
    reserved_bytes: usize,
}

impl BudgetPermit {
    /// Updates the byte accounting if actual decoded size is known mid-task.
    #[allow(dead_code)]
    pub fn adjust_bytes(&mut self, new_bytes: usize) {
        let waiters = {
            let mut g = self.shared.inner.lock().unwrap();
            let shrank = new_bytes < self.reserved_bytes;
            g.active_bytes = g
                .active_bytes
                .saturating_sub(self.reserved_bytes)
                .saturating_add(new_bytes);
            self.reserved_bytes = new_bytes;
            g.peak_bytes = g.peak_bytes.max(g.active_bytes);
            if shrank {
                std::mem::take(&mut g.waiters)
            } else {
                Vec::new()
            }
        };
        if !waiters.is_empty() {
            self.shared.wake_waiters_and_notify(waiters);
        }
    }
}

impl Drop for BudgetPermit {
    fn drop(&mut self) {
        let waiters = {
            let mut g = self.shared.inner.lock().unwrap();
            g.active_count = g.active_count.saturating_sub(1);
            if self.role == DecodeRole::Prefetch {
                g.prefetch_count = g.prefetch_count.saturating_sub(1);
            }
            g.active_bytes = g.active_bytes.saturating_sub(self.reserved_bytes);
            std::mem::take(&mut g.waiters)
        };
        self.shared.wake_waiters_and_notify(waiters);
    }
}

/// Bounded byte tracker for prepared `ColorImage` buffers queued for GPU texture upload.
/// Ensures rapid switching on huge images cannot accumulate unbounded pending upload buffers.
#[derive(Clone)]
pub struct PendingUploadBudget {
    max_bytes: usize,
    state: Arc<Mutex<(usize, usize)>>, // (live_bytes, peak_bytes)
}

impl PendingUploadBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            state: Arc::new(Mutex::new((0, 0))),
        }
    }

    pub fn try_reserve(&self, bytes: usize) -> Option<PendingUploadPermit> {
        let mut g = self.state.lock().unwrap();
        // Allow a lone foreground frame even if single-frame exceeds soft cap,
        // while strictly blocking additional concurrent pending uploads over budget.
        if g.0 > 0 && g.0.saturating_add(bytes) > self.max_bytes {
            return None;
        }
        g.0 = g.0.saturating_add(bytes);
        g.1 = g.1.max(g.0);
        Some(PendingUploadPermit {
            state: self.state.clone(),
            bytes,
        })
    }

    #[allow(dead_code)]
    pub fn live_bytes(&self) -> usize {
        self.state.lock().unwrap().0
    }

    #[allow(dead_code)]
    pub fn peak_bytes(&self) -> usize {
        self.state.lock().unwrap().1
    }
}

pub struct PendingUploadPermit {
    state: Arc<Mutex<(usize, usize)>>,
    bytes: usize,
}

impl Drop for PendingUploadPermit {
    fn drop(&mut self) {
        if let Ok(mut g) = self.state.lock() {
            g.0 = g.0.saturating_sub(self.bytes);
        }
    }
}

/// Computes aspect-preserving target dimensions fitting within BOTH `max_bytes` (4 B/px)
/// and `max_edge` (GPU atlas limit). Returns `(target_w, target_h, was_scaled)`.
pub fn compute_target_dimensions(
    width: u32,
    height: u32,
    max_bytes: usize,
    max_edge: u32,
) -> (u32, u32, bool) {
    if width == 0 || height == 0 {
        return (1, 1, false);
    }
    let mut scale = 1.0_f64;

    let longest = width.max(height);
    if max_edge > 0 && longest > max_edge {
        scale = scale.min(max_edge as f64 / longest as f64);
    }

    let raw_bytes = (width as u128) * (height as u128) * 4;
    let limit = (max_bytes.max(4)) as u128;
    if raw_bytes > limit {
        let byte_scale = (limit as f64 / raw_bytes as f64).sqrt();
        scale = scale.min(byte_scale);
    }

    if scale >= 1.0 {
        return (width, height, false);
    }

    let mut tw = ((width as f64 * scale).round() as u32).max(1);
    let mut th = ((height as f64 * scale).round() as u32).max(1);
    if max_edge > 0 {
        tw = tw.min(max_edge);
        th = th.min(max_edge);
    }

    // Guarantee exact byte bound after integer rounding
    while ((tw as u128) * (th as u128) * 4) > limit && (tw > 1 || th > 1) {
        if tw >= th && tw > 1 {
            tw -= 1;
        } else if th > 1 {
            th -= 1;
        } else {
            break;
        }
    }

    (tw, th, tw != width || th != height)
}
