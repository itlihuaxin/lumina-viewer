use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::UNIX_EPOCH;

use crate::image_engine::budget::{BudgetPermit, DecodeRole, InflightBudget};

struct LatestSlotState<T> {
    pending: Option<T>,
    closed: bool,
    coalesced_count: u64,
}

/// Bounded 1-slot latest-wins concurrent mailbox for foreground decode, path probe, and
/// directional prefetch worker pools (PERF-04).
/// - First input starts immediately on an idle worker (zero fixed debounce).
/// - While workers are busy, continuous inputs overwrite the single unstarted slot so
///   superseded intermediate targets are dropped before probing/decoding and never replayed.
pub struct LatestSlot<T> {
    inner: Arc<(Mutex<LatestSlotState<T>>, Condvar)>,
}

impl<T> Clone for LatestSlot<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T> Default for LatestSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LatestSlot<T> {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(LatestSlotState {
                    pending: None,
                    closed: false,
                    coalesced_count: 0,
                }),
                Condvar::new(),
            )),
        }
    }

    /// Replaces any unstarted pending item with `item` and wakes one worker.
    /// Returns `true` if an unstarted item was overwritten (coalesced).
    pub fn push(&self, item: T) -> bool {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if guard.closed {
            return false;
        }
        let coalesced = guard.pending.replace(item).is_some();
        if coalesced {
            guard.coalesced_count = guard.coalesced_count.saturating_add(1);
        }
        cv.notify_one();
        coalesced
    }

    /// Blocks a worker until a pending item arrives or the slot is closed.
    pub fn take_blocking(&self) -> Option<T> {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        loop {
            if let Some(item) = guard.pending.take() {
                return Some(item);
            }
            if guard.closed {
                return None;
            }
            guard = cv.wait(guard).unwrap();
        }
    }

    #[allow(dead_code)]
    pub fn close(&self) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.closed = true;
        guard.pending = None;
        cv.notify_all();
    }

    #[allow(dead_code)]
    pub fn coalesced_count(&self) -> u64 {
        self.inner.0.lock().unwrap().coalesced_count
    }
}

/// Lightweight file version fingerprint based on size & modification timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileVersion {
    pub len: u64,
    pub modified_nanos: u128,
}

impl FileVersion {
    pub fn from_path(path: &Path) -> Self {
        let Ok(meta) = fs::metadata(path) else {
            return Self::default();
        };
        let modified_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Self {
            len: meta.len(),
            modified_nanos,
        }
    }
}

/// Unique key identifying a specific path at a specific on-disk version.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LoadKey {
    pub path: PathBuf,
    pub version: FileVersion,
}

impl LoadKey {
    pub fn from_path(path: PathBuf) -> Self {
        let version = FileVersion::from_path(&path);
        Self { path, version }
    }
}

struct SharedJobState<T> {
    result: Option<Result<T, String>>,
    wakers: Vec<Waker>,
    active_waiters: usize,
    abandon_wakers: Vec<Waker>,
}

/// Pure-std shared future handle so foreground and background prefetch waiters can join
/// the exact same in-flight decode without running the decoder twice.
/// Tracks active external waiter count so queued producers abort immediately when all
/// waiters cancel/drop.
pub struct SharedJobHandle<T: Clone> {
    state: Arc<Mutex<SharedJobState<T>>>,
}

impl<T: Clone> Clone for SharedJobHandle<T> {
    fn clone(&self) -> Self {
        {
            let mut guard = self.state.lock().unwrap();
            guard.active_waiters = guard.active_waiters.saturating_add(1);
        }
        Self {
            state: self.state.clone(),
        }
    }
}

impl<T: Clone> Drop for SharedJobHandle<T> {
    fn drop(&mut self) {
        let abandon_wakers = {
            let mut guard = self.state.lock().unwrap();
            guard.active_waiters = guard.active_waiters.saturating_sub(1);
            if guard.active_waiters == 0 {
                std::mem::take(&mut guard.abandon_wakers)
            } else {
                Vec::new()
            }
        };
        for w in abandon_wakers {
            w.wake();
        }
    }
}

impl<T: Clone> Future for SharedJobHandle<T> {
    type Output = Result<T, String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref res) = guard.result {
            return Poll::Ready(res.clone());
        }
        guard.wakers.push(cx.waker().clone());
        Poll::Pending
    }
}

struct InflightEntry<T> {
    job_id: u64,
    state: Weak<Mutex<SharedJobState<T>>>,
    role: DecodeRole,
    directory_epoch: u64,
}

type InflightMap<T> = HashMap<LoadKey, InflightEntry<T>>;

/// Producer half of a shared in-flight decode job.
/// Owns identity-fenced removal from `LoadCoordinator::inflight` in BOTH `complete()` and `Drop`,
/// so cancelled UI waiters NEVER strand pixel buffers or stale errors in the inflight table,
/// and an older producer finishing late can NEVER evict a newer job for the same key.
pub struct SharedJobCompleter<T> {
    state: Arc<Mutex<SharedJobState<T>>>,
    inflight: Weak<Mutex<InflightMap<T>>>,
    key: LoadKey,
    job_id: u64,
    completed: bool,
}

impl<T> SharedJobCompleter<T> {
    fn remove_from_inflight(&self) {
        if let Some(map_arc) = self.inflight.upgrade() {
            let mut map = map_arc.lock().unwrap();
            if map
                .get(&self.key)
                .is_some_and(|entry| entry.job_id == self.job_id)
            {
                map.remove(&self.key);
            }
        }
    }

    /// Returns `true` when every UI/prefetch waiter holding a `SharedJobHandle` has been dropped.
    pub fn is_abandoned(&self) -> bool {
        self.state.lock().unwrap().active_waiters == 0
    }

    /// Waits for a foreground `BudgetPermit` from `budget`, or resolves immediately to `None`
    /// if all waiters cancel before a permit becomes available (so cancelled jobs never enter
    /// the decoder).
    pub fn acquire_budget_or_cancel<'a>(
        &'a self,
        budget: &'a InflightBudget,
        estimated_bytes: usize,
    ) -> AcquireBudgetOrCancel<'a, T> {
        AcquireBudgetOrCancel {
            completer: self,
            budget,
            estimated_bytes,
            waiter_id: None,
        }
    }

    pub fn complete(mut self, result: Result<T, String>) {
        self.completed = true;
        // Remove our job entry FIRST (identity-fenced by job_id) before waking waiters so any
        // immediate retry after an Err spawns cleanly without seeing a stale entry.
        self.remove_from_inflight();
        let wakers = {
            let mut guard = self.state.lock().unwrap();
            // Only retain result bytes if at least one live waiter still holds a handle;
            // otherwise drop `result` immediately to free pixels with zero delay.
            if guard.active_waiters > 0 {
                guard.result = Some(result);
            }
            std::mem::take(&mut guard.wakers)
        };
        for w in wakers {
            w.wake();
        }
    }
}

impl<T> Drop for SharedJobCompleter<T> {
    fn drop(&mut self) {
        self.remove_from_inflight();
        if !self.completed {
            let wakers = {
                let mut guard = self.state.lock().unwrap();
                if guard.result.is_none() && guard.active_waiters > 0 {
                    guard.result = Some(Err("加载任务已取消".to_string()));
                }
                std::mem::take(&mut guard.wakers)
            };
            for w in wakers {
                w.wake();
            }
        }
    }
}

pub struct AcquireBudgetOrCancel<'a, T> {
    completer: &'a SharedJobCompleter<T>,
    budget: &'a InflightBudget,
    estimated_bytes: usize,
    waiter_id: Option<u64>,
}

impl<T> Future for AcquireBudgetOrCancel<'_, T> {
    type Output = Option<BudgetPermit>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();
        if this.completer.is_abandoned() {
            return Poll::Ready(None);
        }
        match this.budget.try_acquire_foreground_or_wait(
            this.estimated_bytes,
            &mut this.waiter_id,
            cx.waker(),
        ) {
            Ok(permit) => Poll::Ready(Some(permit)),
            Err(_) => {
                // Register abandon waker and re-check active_waiters under lock to close races.
                let mut guard = this.completer.state.lock().unwrap();
                if guard.active_waiters == 0 {
                    return Poll::Ready(None);
                }
                guard.abandon_wakers.push(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl<T> Drop for AcquireBudgetOrCancel<'_, T> {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            self.budget.unregister_waiter(id);
        }
    }
}

/// Minimal pure-std single-future executor using `thread::park` for background worker threads.
/// Used by both production decode workers and multi-threaded regression tests so async budget
/// waits (`AcquireBudgetOrCancel`, `AcquirePermitFuture`) block worker threads cleanly with
/// event-driven wakeups and zero external runtime overhead.
pub fn block_on_simple<F: Future>(fut: F) -> F::Output {
    use std::task::{RawWaker, RawWakerVTable};
    use std::thread;
    use std::time::Duration;

    struct ThreadWake(thread::Thread);
    fn wake_arc(data: *const ()) {
        let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
        arc.0.unpark();
    }
    fn wake_ref(data: *const ()) {
        let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
        arc.0.unpark();
        std::mem::forget(arc);
    }
    fn clone_arc(data: *const ()) -> RawWaker {
        let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
        let cloned = arc.clone();
        std::mem::forget(arc);
        RawWaker::new(Arc::into_raw(cloned) as *const (), &VTABLE)
    }
    fn drop_arc(data: *const ()) {
        unsafe { drop(Arc::from_raw(data as *const ThreadWake)) };
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_arc, wake_arc, wake_ref, drop_arc);

    let tw = Arc::new(ThreadWake(thread::current()));
    let waker = unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(tw) as *const (), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => thread::park_timeout(Duration::from_millis(200)),
        }
    }
}

/// Runs a foreground decode job under strict `InflightBudget` admission:
/// never invokes `decode_fn` without holding a real `BudgetPermit`, aborts cleanly before
/// decoding if all waiters drop while queued, and guarantees producer-owned inflight cleanup.
pub async fn run_foreground_job<T, F>(
    budget: InflightBudget,
    estimated_bytes: usize,
    completer: SharedJobCompleter<T>,
    decode_fn: F,
) where
    F: FnOnce() -> Result<T, String>,
{
    let Some(_permit) = completer
        .acquire_budget_or_cancel(&budget, estimated_bytes)
        .await
    else {
        return;
    };
    let res = decode_fn();
    completer.complete(res);
}

/// Runs a foreground retry (e.g., after joining a prefetch that skipped an oversized file)
/// under strict async `InflightBudget` admission. Dropping this future cancels waiting before
/// entering `decode_fn`.
#[allow(dead_code)]
pub async fn run_foreground_retry<T, F>(
    budget: InflightBudget,
    estimated_bytes: usize,
    decode_fn: F,
) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String>,
{
    let _permit = budget.acquire_foreground_async(estimated_bytes).await;
    decode_fn()
}

/// Runs a blocking startup preload decode on a dedicated OS thread under the shared `InflightBudget`.
pub fn run_blocking_preload<T, F>(
    budget: &InflightBudget,
    estimated_bytes: usize,
    decode_fn: F,
) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String>,
{
    let _permit = budget
        .acquire_blocking(DecodeRole::Foreground, estimated_bytes)
        .map_err(|_| "无法获取解码内存许可".to_string())?;
    decode_fn()
}

pub enum AcquireJob<T: Clone> {
    /// Joined an existing in-flight decode for the same `(path, file_version)`.
    Joined {
        handle: SharedJobHandle<T>,
        promoted_to_foreground: bool,
    },
    /// Caller owns spawning the background decode and resolving `completer` (which automatically
    /// removes its identity-fenced entry from `inflight` on completion or drop).
    Spawn {
        handle: SharedJobHandle<T>,
        completer: SharedJobCompleter<T>,
        #[allow(dead_code)]
        directory_epoch: u64,
    },
}

/// Thread-safe handle allowing bounded background prefetch workers to probe file headers,
/// check directory epoch fencing, and atomically register in-flight prefetch jobs without
/// performing any synchronous disk I/O on the UI thread.
pub struct PrefetchCoordinatorHandle<T> {
    directory_epoch: Arc<AtomicU64>,
    next_job_id: Arc<AtomicU64>,
    inflight: Arc<Mutex<InflightMap<T>>>,
}

impl<T> Clone for PrefetchCoordinatorHandle<T> {
    fn clone(&self) -> Self {
        Self {
            directory_epoch: self.directory_epoch.clone(),
            next_job_id: self.next_job_id.clone(),
            inflight: self.inflight.clone(),
        }
    }
}

impl<T: Clone> PrefetchCoordinatorHandle<T> {
    pub fn is_epoch_current(&self, expected_epoch: u64) -> bool {
        self.directory_epoch.load(AtomicOrdering::Acquire) == expected_epoch
    }

    /// Atomically verifies `expected_epoch` and claims a new in-flight prefetch slot for `key`.
    /// Returns `None` if directory switched or `key` is already decoding (foreground or prefetch).
    pub fn try_spawn_prefetch_if_epoch(
        &self,
        key: LoadKey,
        expected_epoch: u64,
    ) -> Option<SharedJobCompleter<T>> {
        let mut map = self.inflight.lock().unwrap();
        if self.directory_epoch.load(AtomicOrdering::Acquire) != expected_epoch {
            return None;
        }
        if let Some(existing) = map.get(&key) {
            if existing.state.upgrade().is_some() {
                return None;
            }
            map.remove(&key);
        }

        let job_id = self
            .next_job_id
            .fetch_add(1, AtomicOrdering::Relaxed)
            .wrapping_add(1)
            .max(1);
        let state = Arc::new(Mutex::new(SharedJobState {
            result: None,
            wakers: Vec::new(),
            // Keep active_waiters = 1 while background prefetch owns delivery to UI;
            // if foreground joins while decoding, it bumps active_waiters and shares the result.
            active_waiters: 1,
            abandon_wakers: Vec::new(),
        }));
        let weak_state = Arc::downgrade(&state);
        let completer = SharedJobCompleter {
            state,
            inflight: Arc::downgrade(&self.inflight),
            key: key.clone(),
            job_id,
            completed: false,
        };
        map.insert(
            key,
            InflightEntry {
                job_id,
                state: weak_state,
                role: DecodeRole::Prefetch,
                directory_epoch: expected_epoch,
            },
        );
        Some(completer)
    }
}

/// Executes the complete background prefetch pipeline off the UI thread:
/// 1. Epoch check -> 2. File metadata + header dimension probe -> 3. Re-check epoch ->
/// 4. Strict `InflightBudget` prefetch admission -> 5. Atomic epoch-fenced `LoadCoordinator`
/// registration (so foreground can still join!) -> 6. Decode + self-cleaning completion.
pub fn run_prefetched_probe_and_decode<T, ProbeFn, DecodeFn>(
    coord: &PrefetchCoordinatorHandle<T>,
    budget: &InflightBudget,
    expected_epoch: u64,
    probe_fn: ProbeFn,
    decode_fn: DecodeFn,
) -> Option<(LoadKey, Result<T, String>)>
where
    T: Clone,
    ProbeFn: FnOnce() -> (LoadKey, usize),
    DecodeFn: FnOnce(&LoadKey) -> Result<T, String>,
{
    if !coord.is_epoch_current(expected_epoch) {
        return None;
    }
    let (key, estimated_bytes) = probe_fn();
    if !coord.is_epoch_current(expected_epoch) {
        return None;
    }
    let Ok(_permit) = budget.try_acquire(DecodeRole::Prefetch, estimated_bytes) else {
        return None;
    };
    let completer = coord.try_spawn_prefetch_if_epoch(key.clone(), expected_epoch)?;
    let res = decode_fn(&key);
    completer.complete(res.clone());
    Some((key, res))
}

/// Coordinates in-flight request deduplication (foreground + prefetch sharing one decode)
/// and directory-epoch fencing so stale prefetches from a previous directory never pollute
/// or evict entries belonging to the active directory.
pub struct LoadCoordinator<T: Clone> {
    directory_epoch: Arc<AtomicU64>,
    next_job_id: Arc<AtomicU64>,
    active_directory: Option<PathBuf>,
    inflight: Arc<Mutex<InflightMap<T>>>,
}

impl<T: Clone> Default for LoadCoordinator<T> {
    fn default() -> Self {
        Self {
            directory_epoch: Arc::new(AtomicU64::new(0)),
            next_job_id: Arc::new(AtomicU64::new(0)),
            active_directory: None,
            inflight: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl<T: Clone> LoadCoordinator<T> {
    pub fn directory_epoch(&self) -> u64 {
        self.directory_epoch.load(AtomicOrdering::Acquire)
    }

    pub fn prefetch_handle(&self) -> PrefetchCoordinatorHandle<T> {
        PrefetchCoordinatorHandle {
            directory_epoch: self.directory_epoch.clone(),
            next_job_id: self.next_job_id.clone(),
            inflight: self.inflight.clone(),
        }
    }

    #[cfg(test)]
    pub fn inflight_count(&self) -> usize {
        self.inflight.lock().unwrap().len()
    }

    /// Updates active directory; when switching to a different directory, advances `directory_epoch`
    /// and returns `true` so callers can cancel prior prefetch tasks.
    pub fn set_directory(&mut self, dir: Option<&Path>) -> bool {
        let changed = match (&self.active_directory, dir) {
            (Some(a), Some(b)) => !crate::folder::paths_equal(a, b),
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.active_directory = dir.map(Path::to_path_buf);
            let cur = self
                .directory_epoch
                .fetch_add(1, AtomicOrdering::AcqRel)
                .wrapping_add(1);
            let mut map = self.inflight.lock().unwrap();
            map.retain(|_, entry| {
                entry.state.upgrade().is_some()
                    && (entry.role == DecodeRole::Foreground || entry.directory_epoch == cur)
            });
        }
        changed
    }

    /// Forces advancing directory epoch (e.g. when clearing view or entering standby).
    pub fn invalidate_prefetches(&mut self) {
        let cur = self
            .directory_epoch
            .fetch_add(1, AtomicOrdering::AcqRel)
            .wrapping_add(1);
        let mut map = self.inflight.lock().unwrap();
        map.retain(|_, entry| {
            entry.state.upgrade().is_some()
                && (entry.role == DecodeRole::Foreground || entry.directory_epoch == cur)
        });
    }

    /// Pure in-memory check (zero disk I/O) whether any live job is decoding `path`.
    pub fn has_inflight_path(&self, path: &Path) -> bool {
        let map = self.inflight.lock().unwrap();
        map.iter().any(|(k, entry)| {
            entry.state.upgrade().is_some() && crate::folder::paths_equal(&k.path, path)
        })
    }

    #[allow(dead_code)]
    pub fn inflight_prefetch_count(&self) -> usize {
        let cur = self.directory_epoch();
        let map = self.inflight.lock().unwrap();
        map.values()
            .filter(|e| {
                e.role == DecodeRole::Prefetch
                    && e.directory_epoch == cur
                    && e.state.upgrade().is_some()
            })
            .count()
    }

    #[cfg(test)]
    pub fn is_inflight(&self, key: &LoadKey) -> bool {
        let mut map = self.inflight.lock().unwrap();
        match map.get(key) {
            Some(entry) if entry.state.upgrade().is_some() => true,
            Some(_) => {
                map.remove(key);
                false
            }
            None => false,
        }
    }

    /// Acquires or joins an in-flight decode for `key`.
    /// - If `key` is already decoding (e.g. via prefetch) and `role` is `Foreground`,
    ///   promotes it to `Foreground` and returns `AcquireJob::Joined` — zero duplicate decode!
    pub fn acquire(&mut self, key: LoadKey, role: DecodeRole) -> AcquireJob<T> {
        let epoch = self.directory_epoch();
        let mut map = self.inflight.lock().unwrap();
        if let Some(existing) = map.get_mut(&key) {
            if let Some(state_arc) = existing.state.upgrade() {
                let mut promoted = false;
                if role == DecodeRole::Foreground && existing.role == DecodeRole::Prefetch {
                    existing.role = DecodeRole::Foreground;
                    existing.directory_epoch = epoch;
                    promoted = true;
                }
                {
                    let mut st = state_arc.lock().unwrap();
                    st.active_waiters = st.active_waiters.saturating_add(1);
                }
                return AcquireJob::Joined {
                    handle: SharedJobHandle { state: state_arc },
                    promoted_to_foreground: promoted,
                };
            }
            // Dead weak entry: remove and spawn fresh below.
            map.remove(&key);
        }

        let job_id = self
            .next_job_id
            .fetch_add(1, AtomicOrdering::Relaxed)
            .wrapping_add(1)
            .max(1);
        let state = Arc::new(Mutex::new(SharedJobState {
            result: None,
            wakers: Vec::new(),
            active_waiters: 1,
            abandon_wakers: Vec::new(),
        }));
        let handle = SharedJobHandle {
            state: state.clone(),
        };
        let weak_state = Arc::downgrade(&state);
        let completer = SharedJobCompleter {
            state,
            inflight: Arc::downgrade(&self.inflight),
            key: key.clone(),
            job_id,
            completed: false,
        };
        map.insert(
            key,
            InflightEntry {
                job_id,
                state: weak_state,
                role,
                directory_epoch: epoch,
            },
        );
        AcquireJob::Spawn {
            handle,
            completer,
            directory_epoch: epoch,
        }
    }

    /// Returns `true` iff a completed prefetch still belongs to the active directory epoch.
    pub fn should_commit_prefetch(&self, job_epoch: u64) -> bool {
        job_epoch == self.directory_epoch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_engine::{ImageCache, RenderFrameData, RenderFrames};
    use crate::model::ImageMetadata;
    use image::RgbaImage;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{RawWaker, RawWakerVTable};

    fn noop_waker() -> Waker {
        unsafe fn clone(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        unsafe fn wake(_: *const ()) {}
        unsafe fn wake_by_ref(_: *const ()) {}
        unsafe fn drop(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop);
        unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
    }

    fn poll_once<F: Future + Unpin>(fut: &mut F) -> Poll<F::Output> {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        Pin::new(fut).poll(&mut cx)
    }

    fn make_key(path: &str, ver: u64) -> LoadKey {
        LoadKey {
            path: PathBuf::from(path),
            version: FileVersion {
                len: 100 + ver,
                modified_nanos: 1000 + ver as u128,
            },
        }
    }

    fn dummy_loaded(path: &str, bytes: usize) -> crate::image_engine::LoadedImage {
        let side = ((bytes / 4) as f64).sqrt().ceil().max(1.0) as u32;
        let rgba = RgbaImage::new(side, side);
        let actual = rgba.as_raw().len();
        crate::image_engine::LoadedImage {
            metadata: ImageMetadata {
                path: PathBuf::from(path),
                file_name: path.to_string(),
                file_size: actual as u64,
                format_name: "PNG".to_string(),
                width: side,
                height: side,
                render_width: side,
                render_height: side,
                frame_count: 1,
                is_animated: false,
                has_alpha: false,
                modified_time: None,
                exif: None,
                preview_note: None,
            },
            frame_delays_ms: vec![0],
            base_render: Arc::new(RenderFrames::from_frames(vec![RenderFrameData {
                width: side,
                height: side,
                rgba: Arc::new(rgba.into_raw()),
                delay_ms: 16,
            }])),
            estimated_bytes: actual,
        }
    }

    #[test]
    fn test_p1_04_foreground_joins_inflight_prefetch_decodes_only_once() {
        let decode_calls = Arc::new(AtomicUsize::new(0));
        let mut coord: LoadCoordinator<String> = LoadCoordinator::default();
        coord.set_directory(Some(Path::new(r"C:\DirA")));

        let key_b = make_key(r"C:\DirA\B.png", 1);

        // 1. Prefetch starts decoding B
        let (mut pf_handle, completer) = match coord.acquire(key_b.clone(), DecodeRole::Prefetch) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => {
                decode_calls.fetch_add(1, Ordering::SeqCst);
                (handle, completer)
            }
            AcquireJob::Joined { .. } => panic!("expected first acquire to spawn"),
        };
        assert!(matches!(poll_once(&mut pf_handle), Poll::Pending));

        // 2. While B is still decoding, user switches foreground to B -> MUST join, NOT re-decode
        let mut fg_handle = match coord.acquire(key_b.clone(), DecodeRole::Foreground) {
            AcquireJob::Joined {
                handle,
                promoted_to_foreground,
            } => {
                assert!(promoted_to_foreground);
                handle
            }
            AcquireJob::Spawn { .. } => panic!("foreground must reuse in-flight prefetch"),
        };
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);

        // 3. Single background decode finishes -> BOTH prefetch and foreground receive Ok("B_data")
        completer.complete(Ok("B_data".to_string()));
        assert!(!coord.is_inflight(&key_b));

        assert_eq!(
            poll_once(&mut pf_handle),
            Poll::Ready(Ok("B_data".to_string()))
        );
        assert_eq!(
            poll_once(&mut fg_handle),
            Poll::Ready(Ok("B_data".to_string()))
        );
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_p1_04_directory_switch_drops_stale_prefetch_without_evicting_new_cache() {
        let mut coord: LoadCoordinator<String> = LoadCoordinator::default();
        let mut cache = ImageCache::new(2, 20_000);

        // Start prefetch in DirA
        coord.set_directory(Some(Path::new(r"C:\DirA")));
        let key_old = make_key(r"C:\DirA\old.png", 1);
        let old_epoch = match coord.acquire(key_old.clone(), DecodeRole::Prefetch) {
            AcquireJob::Spawn {
                directory_epoch,
                completer,
                ..
            } => {
                completer.complete(Ok("old".to_string()));
                directory_epoch
            }
            _ => panic!("expected spawn"),
        };

        // Switch to DirB and fill cache with DirB's images (N1, N2)
        assert!(coord.set_directory(Some(Path::new(r"C:\DirB"))));
        let n1 = make_key(r"C:\DirB\N1.png", 1);
        let n2 = make_key(r"C:\DirB\N2.png", 1);
        cache.insert(n1.clone(), dummy_loaded("N1.png", 8_000));
        cache.insert(n2.clone(), dummy_loaded("N2.png", 8_000));
        assert_eq!(cache.len(), 2);

        // Stale DirA prefetch finishes after directory switch -> MUST NOT commit or evict N1/N2!
        assert!(!coord.should_commit_prefetch(old_epoch));
        if coord.should_commit_prefetch(old_epoch) {
            cache.insert(key_old.clone(), dummy_loaded("old.png", 8_000));
        }

        assert!(cache.contains_key(&n1));
        assert!(cache.contains_key(&n2));
        assert!(!cache.contains_key(&key_old));
    }

    #[test]
    fn test_p1_04_failed_decode_allows_clean_retry() {
        let decode_calls = Arc::new(AtomicUsize::new(0));
        let mut coord: LoadCoordinator<String> = LoadCoordinator::default();
        let key = make_key(r"C:\DirA\flaky.png", 1);

        // First attempt fails (producer self-cleans inflight without requiring UI finish())
        let (mut h1, c1) = match coord.acquire(key.clone(), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => {
                decode_calls.fetch_add(1, Ordering::SeqCst);
                (handle, completer)
            }
            _ => panic!("expected spawn"),
        };
        c1.complete(Err("temporary IO lock".to_string()));
        assert!(matches!(poll_once(&mut h1), Poll::Ready(Err(_))));
        assert!(!coord.is_inflight(&key));

        // Second attempt MUST spawn cleanly and succeed
        let (mut h2, c2) = match coord.acquire(key.clone(), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => {
                decode_calls.fetch_add(1, Ordering::SeqCst);
                (handle, completer)
            }
            _ => panic!("retry after failure must spawn fresh decode"),
        };
        c2.complete(Ok("recovered".to_string()));
        assert_eq!(poll_once(&mut h2), Poll::Ready(Ok("recovered".to_string())));
        assert_eq!(decode_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_r2_04_cancelled_foreground_waiters_release_pixels_and_identity_fences_cleanup() {
        let mut coord: LoadCoordinator<Arc<Vec<u8>>> = LoadCoordinator::default();
        coord.set_directory(Some(Path::new(r"C:\DirA")));

        let mut weak_pixels = Vec::new();
        let mut completers = Vec::new();

        for i in 0..24u64 {
            let key = make_key(&format!(r"C:\DirA\img_{i}.png"), i);
            match coord.acquire(key, DecodeRole::Foreground) {
                AcquireJob::Spawn {
                    handle, completer, ..
                } => {
                    // Simulate UI switching away and cancelling/dropping load_task
                    drop(handle);
                    completers.push(completer);
                }
                AcquireJob::Joined { .. } => panic!("expected spawn"),
            }
        }

        // All background producers finish after UI waiters were already dropped
        for c in completers {
            let buf = Arc::new(vec![0xABu8; 4096]);
            weak_pixels.push(Arc::downgrade(&buf));
            c.complete(Ok(buf));
        }

        // Switch directory & enter standby -> zero orphaned entries & 0/24 leaked pixels!
        coord.set_directory(Some(Path::new(r"C:\DirB")));
        coord.invalidate_prefetches();
        assert_eq!(coord.inflight_count(), 0);
        let still_alive = weak_pixels.iter().filter(|w| w.upgrade().is_some()).count();
        assert_eq!(still_alive, 0);

        // Temporary failure with dropped waiter: very first retry MUST spawn fresh decode!
        let flaky = make_key(r"C:\DirB\flaky.png", 1);
        let c_fail = match coord.acquire(flaky.clone(), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => {
                drop(handle);
                completer
            }
            _ => panic!("expected spawn"),
        };
        c_fail.complete(Err("transient error".to_string()));
        assert_eq!(coord.inflight_count(), 0);

        let (mut h_retry, c_retry) = match coord.acquire(flaky.clone(), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => (handle, completer),
            AcquireJob::Joined { .. } => panic!("retry after transient fail must spawn fresh job"),
        };
        c_retry.complete(Ok(Arc::new(vec![7u8; 16])));
        assert!(matches!(poll_once(&mut h_retry), Poll::Ready(Ok(_))));
        assert_eq!(coord.inflight_count(), 0);

        // Identity-fenced cleanup: stale prefetch from old directory replaced by new job for same key
        // MUST NOT remove the newer job when the old producer finishes late!
        let same_key = make_key(r"C:\DirB\shared.png", 99);
        let c_old = match coord.acquire(same_key.clone(), DecodeRole::Prefetch) {
            AcquireJob::Spawn { completer, .. } => completer,
            _ => panic!("expected spawn"),
        };
        coord.invalidate_prefetches();
        let (mut h_new, c_new) = match coord.acquire(same_key.clone(), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => (handle, completer),
            _ => panic!("expected fresh spawn after prefetch invalidation"),
        };
        // Old producer finishes late -> MUST NOT remove h_new's inflight entry!
        c_old.complete(Ok(Arc::new(vec![1u8; 8])));
        assert!(coord.is_inflight(&same_key));
        c_new.complete(Ok(Arc::new(vec![2u8; 8])));
        assert!(!coord.is_inflight(&same_key));
        assert_eq!(
            poll_once(&mut h_new).map(|r| r.map(|v| v[0])),
            Poll::Ready(Ok(2u8))
        );
    }

    #[test]
    fn test_r2_05_budget_exhaustion_blocks_real_decoder_entry_across_all_paths() {
        use crate::image_engine::budget::DecodeBudget;
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        // Minimal blocking single-future executor using thread::park so we test REAL async wakeups
        fn block_on<F: Future>(fut: F) -> F::Output {
            struct ThreadWake(thread::Thread);
            fn wake_arc(data: *const ()) {
                let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
                arc.0.unpark();
            }
            fn wake_ref(data: *const ()) {
                let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
                arc.0.unpark();
                std::mem::forget(arc);
            }
            fn clone_arc(data: *const ()) -> RawWaker {
                let arc = unsafe { Arc::from_raw(data as *const ThreadWake) };
                let cloned = arc.clone();
                std::mem::forget(arc);
                RawWaker::new(Arc::into_raw(cloned) as *const (), &VTABLE)
            }
            fn drop_arc(data: *const ()) {
                unsafe { drop(Arc::from_raw(data as *const ThreadWake)) };
            }
            static VTABLE: RawWakerVTable =
                RawWakerVTable::new(clone_arc, wake_arc, wake_ref, drop_arc);

            let tw = Arc::new(ThreadWake(thread::current()));
            let waker =
                unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(tw) as *const (), &VTABLE)) };
            let mut cx = Context::from_waker(&waker);
            let mut fut = std::pin::pin!(fut);
            loop {
                match fut.as_mut().poll(&mut cx) {
                    Poll::Ready(val) => return val,
                    Poll::Pending => thread::park_timeout(Duration::from_millis(200)),
                }
            }
        }

        let cfg = DecodeBudget {
            max_single_image_bytes: 128,
            max_decode_peak_bytes: 256,
            max_cache_bytes: 256,
            max_cache_entries: 4,
            max_inflight_bytes: 192, // 128 + 128 = 256 > 192 -> 2nd 128B task MUST wait!
            max_concurrent_decodes: 2,
            max_concurrent_prefetches: 1,
            max_prefetch_entry_bytes: 64,
            max_texture_edge: 16384,
            ..DecodeBudget::default()
        };
        let budget = InflightBudget::new(cfg);
        let mut coord: LoadCoordinator<u32> = LoadCoordinator::default();

        let in_decoder_now = Arc::new(AtomicUsize::new(0));
        let max_in_decoder = Arc::new(AtomicUsize::new(0));
        let enter_count = Arc::new(AtomicUsize::new(0));

        let bump_enter = |now: &AtomicUsize, max_seen: &AtomicUsize, total: &AtomicUsize| {
            total.fetch_add(1, Ordering::SeqCst);
            let cur = now.fetch_add(1, Ordering::SeqCst) + 1;
            max_seen.fetch_max(cur, Ordering::SeqCst);
        };

        // --- Path 1: Normal foreground load queued while another 128B foreground is inside decoder ---
        let (t1_entered_tx, t1_entered_rx) = mpsc::channel();
        let (t1_release_tx, t1_release_rx) = mpsc::channel();

        let (h1, c1) = match coord.acquire(make_key("a.png", 1), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => (handle, completer),
            _ => panic!("expected spawn"),
        };
        let (h2, c2) = match coord.acquire(make_key("b.png", 2), DecodeRole::Foreground) {
            AcquireJob::Spawn {
                handle, completer, ..
            } => (handle, completer),
            _ => panic!("expected spawn"),
        };

        let b1 = budget.clone();
        let (now1, max1, ent1) = (
            in_decoder_now.clone(),
            max_in_decoder.clone(),
            enter_count.clone(),
        );
        let j1 = thread::spawn(move || {
            block_on(run_foreground_job(b1, 128, c1, move || {
                bump_enter(&now1, &max1, &ent1);
                t1_entered_tx.send(()).unwrap();
                t1_release_rx.recv().unwrap();
                now1.fetch_sub(1, Ordering::SeqCst);
                Ok(1)
            }));
        });
        t1_entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let b2 = budget.clone();
        let (now2, max2, ent2) = (
            in_decoder_now.clone(),
            max_in_decoder.clone(),
            enter_count.clone(),
        );
        let j2 = thread::spawn(move || {
            block_on(run_foreground_job(b2, 128, c2, move || {
                bump_enter(&now2, &max2, &ent2);
                now2.fetch_sub(1, Ordering::SeqCst);
                Ok(2)
            }));
        });

        // While Job 1 holds 128B of 192B budget, Job 2 (128B) MUST NOT enter decoder!
        thread::sleep(Duration::from_millis(40));
        assert_eq!(enter_count.load(Ordering::SeqCst), 1);
        assert_eq!(in_decoder_now.load(Ordering::SeqCst), 1);

        // --- Path 2: Cancelled foreground while waiting for budget NEVER enters decoder ---
        let (h3_cancel, c3_cancel) =
            match coord.acquire(make_key("cancelled.png", 3), DecodeRole::Foreground) {
                AcquireJob::Spawn {
                    handle, completer, ..
                } => (handle, completer),
                _ => panic!("expected spawn"),
            };
        let b3 = budget.clone();
        let (now3, max3, ent3) = (
            in_decoder_now.clone(),
            max_in_decoder.clone(),
            enter_count.clone(),
        );
        let j3 = thread::spawn(move || {
            block_on(run_foreground_job(b3, 128, c3_cancel, move || {
                bump_enter(&now3, &max3, &ent3);
                now3.fetch_sub(1, Ordering::SeqCst);
                Ok(3)
            }));
        });
        thread::sleep(Duration::from_millis(20));
        assert_eq!(enter_count.load(Ordering::SeqCst), 1);
        // Drop waiter while Job 3 is queued -> wakes & exits immediately without entering decoder!
        drop(h3_cancel);
        j3.join().unwrap();
        assert_eq!(enter_count.load(Ordering::SeqCst), 1);

        // Release Job 1 -> Job 2 immediately acquires permit and completes
        t1_release_tx.send(()).unwrap();
        j1.join().unwrap();
        j2.join().unwrap();
        assert_eq!(block_on(h1), Ok(1));
        assert_eq!(block_on(h2), Ok(2));
        assert_eq!(enter_count.load(Ordering::SeqCst), 2);
        assert_eq!(max_in_decoder.load(Ordering::SeqCst), 1);
        assert_eq!(coord.inflight_count(), 0);
        assert_eq!(budget.snapshot().active_bytes, 0);

        // --- Path 3: Startup preload + promoted foreground retry share the EXACT same budget ---
        let (pre_entered_tx, pre_entered_rx) = mpsc::channel();
        let (pre_release_tx, pre_release_rx) = mpsc::channel();
        let b_pre = budget.clone();
        let (now_p, max_p, ent_p) = (
            in_decoder_now.clone(),
            max_in_decoder.clone(),
            enter_count.clone(),
        );
        let j_pre = thread::spawn(move || {
            run_blocking_preload(&b_pre, 128, move || {
                bump_enter(&now_p, &max_p, &ent_p);
                pre_entered_tx.send(()).unwrap();
                pre_release_rx.recv().unwrap();
                now_p.fetch_sub(1, Ordering::SeqCst);
                Err::<u32, String>("preload simulated failure".to_string())
            })
        });
        pre_entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let b_retry = budget.clone();
        let (now_r, max_r, ent_r) = (
            in_decoder_now.clone(),
            max_in_decoder.clone(),
            enter_count.clone(),
        );
        let j_retry = thread::spawn(move || {
            block_on(run_foreground_retry(b_retry, 128, move || {
                bump_enter(&now_r, &max_r, &ent_r);
                now_r.fetch_sub(1, Ordering::SeqCst);
                Ok(42u32)
            }))
        });

        // While startup preload holds 128B, promoted retry (128B) MUST NOT enter decoder!
        thread::sleep(Duration::from_millis(40));
        assert_eq!(enter_count.load(Ordering::SeqCst), 3);
        assert_eq!(in_decoder_now.load(Ordering::SeqCst), 1);

        // Startup preload fails -> RAII permit drops -> promoted retry enters and succeeds!
        pre_release_tx.send(()).unwrap();
        assert!(j_pre.join().unwrap().is_err());
        assert_eq!(j_retry.join().unwrap(), Ok(42));
        assert_eq!(enter_count.load(Ordering::SeqCst), 4);
        assert_eq!(max_in_decoder.load(Ordering::SeqCst), 1);
        assert_eq!(budget.snapshot().active_count, 0);
        assert_eq!(budget.snapshot().active_bytes, 0);
    }

    #[test]
    fn test_r2_07_delayed_header_probe_never_blocks_ui_and_fences_directory_epoch() {
        use crate::image_engine::budget::DecodeBudget;
        use std::thread;
        use std::time::{Duration, Instant};

        let mut coord: LoadCoordinator<String> = LoadCoordinator::default();
        let budget = InflightBudget::new(DecodeBudget::default());
        coord.set_directory(Some(Path::new(r"\\SlowNas\DirA")));

        let epoch_a = coord.directory_epoch();
        let handle = coord.prefetch_handle();
        let bg_budget = budget.clone();
        let decode_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_stale = decode_calls.clone();

        // 1. Dispatch slow 120ms header probe in background -> UI scheduling returns immediately!
        let ui_start = Instant::now();
        let stale_worker = thread::spawn(move || {
            run_prefetched_probe_and_decode(
                &handle,
                &bg_budget,
                epoch_a,
                || {
                    // Simulate slow network/HDD stat + header read
                    thread::sleep(Duration::from_millis(120));
                    (make_key(r"\\SlowNas\DirA\neighbor.png", 1), 16_384)
                },
                move |_| {
                    calls_for_stale.fetch_add(1, Ordering::SeqCst);
                    Ok("stale-pixels".to_string())
                },
            )
        });
        let ui_dispatch_elapsed = ui_start.elapsed();
        assert!(
            ui_dispatch_elapsed < Duration::from_millis(20),
            "UI prefetch dispatch must never block on slow header probe (took {ui_dispatch_elapsed:?})"
        );

        // 2. While the slow header probe is STILL running, UI keyboard/mouse switches to DirB!
        let switch_start = Instant::now();
        assert!(coord.set_directory(Some(Path::new(r"C:\FastLocal\DirB"))));
        assert!(switch_start.elapsed() < Duration::from_millis(5));

        // 3. When slow DirA probe eventually wakes up, epoch fence aborts BEFORE budget or decode!
        let stale_out = stale_worker.join().unwrap();
        assert!(stale_out.is_none());
        assert_eq!(decode_calls.load(Ordering::SeqCst), 0);
        assert_eq!(budget.snapshot().active_count, 0);
        assert_eq!(coord.inflight_count(), 0);

        // 4. Active DirB probe with unchanged epoch completes cleanly & releases budget/inflight
        let epoch_b = coord.directory_epoch();
        let handle_b = coord.prefetch_handle();
        let bg_budget_b = budget.clone();
        let calls_for_ok = decode_calls.clone();
        let ok_worker = thread::spawn(move || {
            run_prefetched_probe_and_decode(
                &handle_b,
                &bg_budget_b,
                epoch_b,
                || {
                    thread::sleep(Duration::from_millis(20));
                    (make_key(r"C:\FastLocal\DirB\next.png", 2), 16_384)
                },
                move |_| {
                    calls_for_ok.fetch_add(1, Ordering::SeqCst);
                    Ok("fresh-pixels".to_string())
                },
            )
        });
        let (ok_key, ok_res) = ok_worker.join().unwrap().expect("active epoch prefetch");
        assert_eq!(ok_key.path, PathBuf::from(r"C:\FastLocal\DirB\next.png"));
        assert_eq!(ok_res, Ok("fresh-pixels".to_string()));
        assert!(coord.should_commit_prefetch(epoch_b));
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);
        assert_eq!(budget.snapshot().active_count, 0);
        assert_eq!(coord.inflight_count(), 0);
    }

    #[test]
    fn test_perf_04_rapid_hold_reverse_coalesces_unstarted_and_never_replays_stale() {
        use std::sync::Barrier;
        use std::thread;
        use std::time::Duration;

        // 1-worker latest-wins decode queue simulating rapid holding Right (0..20) then reversing Left (19..15)
        let slot: LatestSlot<(u64, usize)> = LatestSlot::new();
        let worker_slot = slot.clone();
        let started_first = Arc::new(Barrier::new(2));
        let release_first = Arc::new(Barrier::new(2));
        let started_first_w = started_first.clone();
        let release_first_w = release_first.clone();
        let latest_gen = Arc::new(AtomicU64::new(0));
        let latest_gen_w = latest_gen.clone();
        let executed = Arc::new(Mutex::new(Vec::<(u64, usize)>::new()));
        let executed_w = executed.clone();

        let worker = thread::spawn(move || {
            let mut first = true;
            while let Some((gen_id, img_idx)) = worker_slot.take_blocking() {
                if first {
                    first = false;
                    started_first_w.wait();
                    release_first_w.wait();
                } else if latest_gen_w.load(AtomicOrdering::Acquire) != gen_id {
                    continue;
                }
                executed_w.lock().unwrap().push((gen_id, img_idx));
            }
        });

        // 1. First keypress (img 1) MUST start immediately with zero debounce!
        latest_gen.store(1, AtomicOrdering::Release);
        assert!(!slot.push((1, 1)));
        started_first.wait();

        // 2. While img 1 is decoding, user holds Right through 2..=20 then reverses Left back to 15
        let mut gen_id = 1u64;
        for idx in (2..=20).chain((15..=19).rev()) {
            gen_id += 1;
            latest_gen.store(gen_id, AtomicOrdering::Release);
            slot.push((gen_id, idx));
        }
        let final_gen = gen_id;

        // Release img 1 -> worker MUST jump directly to final target (idx=15) without replaying 2..20!
        release_first.wait();
        for _ in 0..100 {
            if executed.lock().unwrap().len() >= 2 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        slot.close();
        worker.join().unwrap();

        let ran = executed.lock().unwrap().clone();
        assert_eq!(
            ran.len(),
            2,
            "must execute only first immediate input and final target, got {ran:?}"
        );
        assert_eq!(ran[0], (1, 1));
        assert_eq!(ran[1], (final_gen, 15));
        assert!(
            slot.coalesced_count() >= 22,
            "intermediate unstarted targets must be coalesced before decoding (got {})",
            slot.coalesced_count()
        );
    }

    #[test]
    fn test_perf_04_bounded_probe_and_decode_concurrency_across_directory_switches() {
        use crate::image_engine::budget::DecodeBudget;
        use std::thread;
        use std::time::Duration;

        // Single persistent prefetch worker fed by LatestSlot: even if directories switch 6 times
        // rapidly, actual concurrent header probes + decodes NEVER exceed 1!
        let slot: LatestSlot<(u64, PathBuf)> = LatestSlot::new();
        let worker_slot = slot.clone();
        let mut coord: LoadCoordinator<String> = LoadCoordinator::default();
        let handle = coord.prefetch_handle();
        let budget = InflightBudget::new(DecodeBudget {
            max_concurrent_decodes: 2,
            max_concurrent_prefetches: 1,
            max_inflight_bytes: 64_000,
            max_prefetch_entry_bytes: 32_000,
            ..DecodeBudget::default()
        });
        let bg_budget = budget.clone();
        let cur_conc = Arc::new(AtomicUsize::new(0));
        let max_conc = Arc::new(AtomicUsize::new(0));
        let cur_conc_w = cur_conc.clone();
        let max_conc_w = max_conc.clone();
        let completed_epochs = Arc::new(Mutex::new(Vec::<u64>::new()));
        let completed_w = completed_epochs.clone();

        let worker = thread::spawn(move || {
            while let Some((epoch, path)) = worker_slot.take_blocking() {
                if !handle.is_epoch_current(epoch) {
                    continue;
                }
                let out = run_prefetched_probe_and_decode(
                    &handle,
                    &bg_budget,
                    epoch,
                    || {
                        let c = cur_conc_w.fetch_add(1, Ordering::SeqCst) + 1;
                        max_conc_w.fetch_max(c, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(25));
                        cur_conc_w.fetch_sub(1, Ordering::SeqCst);
                        (make_key(path.to_str().unwrap(), epoch), 8_000)
                    },
                    |k| Ok(format!("decoded:{}", k.path.display())),
                );
                if out.is_some() {
                    completed_w.lock().unwrap().push(epoch);
                }
            }
        });

        // Rapidly switch across 6 directories while pushing prefetch candidates
        let mut final_epoch = 0;
        for d in 0..6u64 {
            let dir = PathBuf::from(format!(r"C:\Dir{d}"));
            coord.set_directory(Some(&dir));
            final_epoch = coord.directory_epoch();
            slot.push((final_epoch, dir.join("next.jpg")));
            thread::sleep(Duration::from_millis(5));
        }

        // Wait for final epoch to complete
        for _ in 0..100 {
            if completed_epochs.lock().unwrap().contains(&final_epoch) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        slot.close();
        worker.join().unwrap();

        assert_eq!(
            max_conc.load(Ordering::SeqCst),
            1,
            "actual probe/decode concurrency across rapid directory switches must stay <= 1"
        );
        assert!(completed_epochs.lock().unwrap().contains(&final_epoch));
    }

    #[test]
    fn test_perf_04_same_path_file_update_reloads_newer_version_and_blocks_older_result() {
        use std::fs;
        use std::thread;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lumina_perf04_update_{unique}.png"));
        fs::write(&path, b"version-1-bytes").unwrap();
        let key_v1 = LoadKey::from_path(path.clone());

        let mut cache = ImageCache::new(4, 1_000_000);
        cache.insert(key_v1.clone(), dummy_loaded(path.to_str().unwrap(), 1024));
        assert!(cache.get_key(&key_v1).is_some());

        // Overwrite same path with different size & timestamp -> FileVersion MUST change
        thread::sleep(Duration::from_millis(20));
        fs::write(&path, b"version-2-longer-updated-bytes-payload").unwrap();
        let key_v2 = LoadKey::from_path(path.clone());
        let _ = fs::remove_file(&path);

        assert_ne!(key_v1.version, key_v2.version);
        assert!(
            cache.get_key(&key_v2).is_none(),
            "cache MUST miss stale v1 when file on disk updated to v2"
        );
        // Inserting v2 evicts stale v1 for the same path
        let evicted = cache.insert(key_v2.clone(), dummy_loaded(path.to_str().unwrap(), 2048));
        assert_eq!(evicted.len(), 1);
        assert!(cache.get_key(&key_v2).is_some());
        assert!(cache.get_key(&key_v1).is_none());
    }
}
