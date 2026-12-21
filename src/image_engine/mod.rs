pub mod budget;
pub mod decode;
pub mod loader;
pub mod metadata;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use image::RgbaImage;

use crate::image_engine::budget::{DecodeBudget, DecodeRole};
use crate::image_engine::decode::{apply_transform, decode_image_file_with_budget_prof};
use crate::image_engine::loader::LoadKey;
use crate::model::session::RenderId;
use crate::model::{ImageMetadata, TransformState};

pub const PREFETCH_BUDGET_SKIP_PREFIX: &str = "__PREFETCH_BUDGET_SKIP__:";

/// Single decoded RGBA8 animation/static frame stored in-place via `Arc<Vec<u8>>`
/// so moving from `RgbaImage::into_raw()` performs ZERO full-frame pixel copy (PERF-03!).
#[derive(Clone)]
pub struct RenderFrameData {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
    #[allow(dead_code)]
    pub delay_ms: u32,
}

impl RenderFrameData {
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }

    #[inline]
    pub fn data_ptr_key(&self) -> usize {
        Arc::as_ptr(&self.rgba) as usize
    }
}

/// Immutable, framework-agnostic pixel container holding a single straight-RGBA8 copy
/// of all frames plus a unique `RenderId` for GPU texture identity and paint-state tracking.
pub struct RenderFrames {
    pub id: RenderId,
    pub frames: Vec<RenderFrameData>,
}

impl RenderFrames {
    pub fn from_frames(frames: Vec<RenderFrameData>) -> Self {
        Self {
            id: RenderId::next(),
            frames,
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn size(&self, index: usize) -> (u32, u32) {
        self.frames
            .get(index)
            .map(|f| (f.width, f.height))
            .unwrap_or((0, 0))
    }

    pub fn frame_byte_len(&self, index: usize) -> usize {
        self.frames.get(index).map(|f| f.byte_len()).unwrap_or(0)
    }

    #[allow(dead_code)]
    pub fn total_frame_bytes(&self) -> usize {
        self.frames.iter().map(RenderFrameData::byte_len).sum()
    }

    pub fn as_bytes(&self, index: usize) -> Option<&[u8]> {
        self.frames.get(index).map(|f| f.rgba.as_slice())
    }

    /// Converts frame `index` into an `Arc<egui::ColorImage>`.
    /// When `has_alpha == false`, skips per-pixel unmultiplied->premultiplied alpha math and
    /// copies opaque RGBA bytes directly (~3-5x faster on large JPEGs/PNGs).
    pub fn to_color_image_arc(
        &self,
        index: usize,
        has_alpha: bool,
    ) -> Option<Arc<egui::ColorImage>> {
        let frame = self.frames.get(index)?;
        let resolution = [frame.width as usize, frame.height as usize];
        let img = if !has_alpha {
            let pixels = frame
                .rgba
                .chunks_exact(4)
                .map(|p| egui::Color32::from_rgba_premultiplied(p[0], p[1], p[2], 255))
                .collect();
            egui::ColorImage::new(resolution, pixels)
        } else {
            egui::ColorImage::from_rgba_unmultiplied(resolution, frame.rgba.as_slice())
        };
        Some(Arc::new(img))
    }
}

/// Holds a single straight-RGBA8 pixel representation inside `base_render` (eliminating duplicate
/// CPU copies and eliminating any RGBA<->BGRA channel swap overhead).
#[derive(Clone)]
pub struct LoadedImage {
    pub metadata: ImageMetadata,
    pub frame_delays_ms: Vec<u32>,
    pub base_render: Arc<RenderFrames>,
    pub estimated_bytes: usize,
}

impl LoadedImage {
    #[allow(dead_code)]
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        Self::load_from_path_with_budget(path, &DecodeBudget::default(), DecodeRole::Foreground)
    }

    pub fn load_from_path_with_budget(
        path: &Path,
        budget: &DecodeBudget,
        role: DecodeRole,
    ) -> Result<Self, String> {
        Self::load_from_path_with_budget_prof(path, budget, role, 0)
    }

    pub fn load_from_path_with_budget_prof(
        path: &Path,
        budget: &DecodeBudget,
        role: DecodeRole,
        req_id: u64,
    ) -> Result<Self, String> {
        let decoded = decode_image_file_with_budget_prof(path, budget, role, req_id)?;
        let estimated_bytes = decoded.byte_size_estimate();
        let metadata = decoded.metadata;

        let mut frame_delays_ms = Vec::with_capacity(decoded.frames.len());
        let mut render_frames = Vec::with_capacity(decoded.frames.len());

        // Move each decoded frame straight into single-copy Arc<Vec<u8>> (ZERO memcpy!)
        for frame in decoded.frames {
            let (width, height) = frame.rgba.dimensions();
            frame_delays_ms.push(frame.delay_ms);
            render_frames.push(RenderFrameData {
                width,
                height,
                rgba: Arc::new(frame.rgba.into_raw()),
                delay_ms: frame.delay_ms.max(16),
            });
        }

        Ok(Self {
            metadata,
            frame_delays_ms,
            base_render: Arc::new(RenderFrames::from_frames(render_frames)),
            estimated_bytes,
        })
    }
}

/// Builds a transformed `RenderFrames` directly from the straight-RGBA8 frames in `base`.
/// Retained for CPU-vs-GPU cross-checking in unit tests; production UI rotates/flips on GPU via Mesh UVs.
#[cfg(test)]
pub fn build_transformed_render(
    base: &RenderFrames,
    delays_ms: &[u32],
    transform: TransformState,
) -> Arc<RenderFrames> {
    let count = base.frame_count();
    let mut out_frames = Vec::with_capacity(count);
    for idx in 0..count {
        let (w, h) = base.size(idx);
        let Some(bytes) = base.as_bytes(idx) else {
            continue;
        };
        let Some(rgba) = RgbaImage::from_raw(w, h, bytes.to_vec()) else {
            continue;
        };
        let transformed = apply_transform(&rgba, transform);
        let (tw, th) = transformed.dimensions();
        let delay_ms = delays_ms.get(idx).copied().unwrap_or(100).max(16);
        out_frames.push(RenderFrameData {
            width: tw,
            height: th,
            rgba: Arc::new(transformed.into_raw()),
            delay_ms,
        });
    }
    Arc::new(RenderFrames::from_frames(out_frames))
}

/// Extracts a single frame as straight RGBA bytes (on demand, e.g. for Windows clipboard copy),
/// applying `transform` if non-identity.
pub fn extract_frame_rgba(
    base: &RenderFrames,
    frame_index: usize,
    transform: TransformState,
) -> Option<(u32, u32, Vec<u8>)> {
    let idx = frame_index.min(base.frame_count().saturating_sub(1));
    let (w, h) = base.size(idx);
    let bytes = base.as_bytes(idx)?;
    if transform.is_identity() {
        Some((w, h, bytes.to_vec()))
    } else {
        let rgba = RgbaImage::from_raw(w, h, bytes.to_vec())?;
        let transformed = apply_transform(&rgba, transform);
        let (tw, th) = transformed.dimensions();
        Some((tw, th, transformed.into_raw()))
    }
}

pub struct ImageCache {
    entries: HashMap<LoadKey, LoadedImage>,
    order: VecDeque<LoadKey>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for ImageCache {
    fn default() -> Self {
        let b = DecodeBudget::default();
        Self::new(b.max_cache_entries, b.max_cache_bytes)
    }
}

impl ImageCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    #[allow(dead_code)]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Computes deduplicated live CPU pixel bytes across all cached entries plus an optional
    /// currently displayed `RenderFrames`, deduplicating shared `Arc<Vec<u8>>` pointers (PERF-03).
    #[allow(dead_code)]
    pub fn dedup_pixel_bytes(&self, active_render: Option<&RenderFrames>) -> usize {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut total = 0usize;
        for item in self.entries.values() {
            for frame in &item.base_render.frames {
                if seen.insert(frame.data_ptr_key()) {
                    total = total.saturating_add(frame.byte_len());
                }
            }
        }
        if let Some(active) = active_render {
            for frame in &active.frames {
                if seen.insert(frame.data_ptr_key()) {
                    total = total.saturating_add(frame.byte_len());
                }
            }
        }
        total
    }

    pub fn contains_key(&self, key: &LoadKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Pure in-memory path check (zero disk I/O) used on the UI thread to skip
    /// spawning redundant background prefetch probes for already-cached files.
    pub fn contains_path(&self, path: &Path) -> bool {
        self.entries
            .keys()
            .any(|k| crate::folder::paths_equal(&k.path, path))
    }

    pub fn get_key(&mut self, key: &LoadKey) -> Option<LoadedImage> {
        let item = self.entries.get(key)?.clone();
        self.touch(key);
        Some(item)
    }

    /// Inserts an image strictly respecting `max_bytes` and `max_entries`.
    /// Also removes any older cached version of the same path.
    /// If a single item exceeds `max_bytes`, it is NOT retained in cache.
    pub fn insert(&mut self, key: LoadKey, item: LoadedImage) -> Vec<RenderId> {
        let mut evicted = self.remove_path(&key.path);

        // Strict single-entry budget enforcement: never retain an oversized entry in cache
        if item.estimated_bytes > self.max_bytes {
            return evicted;
        }

        // Evict oldest entries BEFORE inserting so cache bytes stay bounded
        while !self.order.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(item.estimated_bytes) > self.max_bytes)
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(old) = self.entries.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
                    evicted.push(old.base_render.id);
                }
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(item.estimated_bytes);
        self.entries.insert(key.clone(), item);
        self.order.push_back(key);
        evicted
    }

    pub fn remove_path(&mut self, path: &Path) -> Vec<RenderId> {
        let matching: Vec<LoadKey> = self
            .entries
            .keys()
            .filter(|k| crate::folder::paths_equal(&k.path, path))
            .cloned()
            .collect();
        let mut removed = Vec::new();
        for key in matching {
            self.order.retain(|k| k != &key);
            if let Some(old) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
                removed.push(old.base_render.id);
            }
        }
        removed
    }

    /// Clears all cached entries (e.g. when entering standby) and returns their `RenderId`s
    /// so the GPU texture cache can immediately release VRAM.
    pub fn clear(&mut self) -> Vec<RenderId> {
        self.order.clear();
        self.total_bytes = 0;
        self.entries
            .drain()
            .map(|(_, item)| item.base_render.id)
            .collect()
    }

    fn touch(&mut self, key: &LoadKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if let Some(k) = self.order.remove(pos) {
                self.order.push_back(k);
            }
        }
    }
}

/// Independent telemetry snapshot for GPU texture residency (estimated via `TextureHandle::byte_size()`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct GpuCacheStats {
    pub total_bytes: usize,
    pub entry_count: usize,
    pub peak_bytes: usize,
    pub eviction_count: u64,
}

/// LRU-bounded GPU texture cache with independent byte budget, active-frame protection
/// (single frames exceeding the soft budget release all other textures without thrashing the
/// active frame), and sliding neighbor-frame limits for animated GIF/WebP images (PERF-03).
pub struct GpuTextureCache<T> {
    entries: HashMap<(RenderId, usize), (T, usize)>,
    lru: VecDeque<(RenderId, usize)>,
    total_bytes: usize,
    soft_budget_bytes: usize,
    max_animated_frames: usize,
    peak_bytes: usize,
    eviction_count: u64,
}

impl<T> Default for GpuTextureCache<T> {
    fn default() -> Self {
        let b = DecodeBudget::default();
        Self::new(b.max_gpu_texture_bytes, b.max_animated_gpu_frames)
    }
}

impl<T> GpuTextureCache<T> {
    pub fn new(soft_budget_bytes: usize, max_animated_frames: usize) -> Self {
        Self {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            total_bytes: 0,
            soft_budget_bytes: soft_budget_bytes.max(1),
            max_animated_frames: max_animated_frames.max(1),
            peak_bytes: 0,
            eviction_count: 0,
        }
    }

    pub fn get_and_touch(&mut self, key: &(RenderId, usize)) -> Option<&T> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key).map(|(handle, _)| handle)
    }

    /// Inserts `(key, handle, byte_size)` and enforces:
    /// 1. Animated frame windowing (`animated_window = Some((render_id, cur_frame, frame_count))`)
    ///    so long GIF/WebP animations retain at most `max_animated_frames` textures in VRAM.
    /// 2. Soft byte LRU eviction across all non-protected textures, strictly protecting
    ///    `protected_key` (never thrashes an oversized currently displayed frame).
    pub fn insert_with_protection(
        &mut self,
        key: (RenderId, usize),
        handle: T,
        byte_size: usize,
        protected_key: (RenderId, usize),
        animated_window: Option<(RenderId, usize, usize)>,
    ) {
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            self.lru.retain(|k| k != &key);
        }

        // Bound animated frames of this RenderId to a small sliding window around cur_frame
        if let Some((anim_id, cur_frame, frame_count)) = animated_window {
            if frame_count > self.max_animated_frames {
                let mut keep: HashSet<usize> = HashSet::with_capacity(self.max_animated_frames);
                keep.insert(cur_frame);
                // Keep immediate next frames & previous frame within max_animated_frames window
                for offset in 1..self.max_animated_frames {
                    keep.insert((cur_frame + offset) % frame_count);
                }
                let stale_anim_keys: Vec<(RenderId, usize)> = self
                    .entries
                    .keys()
                    .copied()
                    .filter(|&(rid, fidx)| {
                        rid == anim_id && (rid, fidx) != protected_key && !keep.contains(&fidx)
                    })
                    .collect();
                for stale in stale_anim_keys {
                    self.remove_key(&stale);
                }
            }
        }

        self.entries.insert(key, (handle, byte_size));
        self.lru.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(byte_size);

        // Evict oldest non-protected textures until within soft budget
        while self.total_bytes > self.soft_budget_bytes {
            let victim = self.lru.iter().copied().find(|&k| k != protected_key);
            let Some(victim_key) = victim else {
                // Only protected_key remains (single frame exceeds soft budget) -> keep resident!
                break;
            };
            self.remove_key(&victim_key);
        }

        self.peak_bytes = self.peak_bytes.max(self.total_bytes);
    }

    pub fn remove_render(&mut self, render_id: RenderId) {
        let keys: Vec<(RenderId, usize)> = self
            .entries
            .keys()
            .copied()
            .filter(|&(rid, _)| rid == render_id)
            .collect();
        for k in keys {
            self.remove_key(&k);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.total_bytes = 0;
    }

    #[allow(dead_code)]
    pub fn stats(&self) -> GpuCacheStats {
        GpuCacheStats {
            total_bytes: self.total_bytes,
            entry_count: self.entries.len(),
            peak_bytes: self.peak_bytes,
            eviction_count: self.eviction_count,
        }
    }

    fn remove_key(&mut self, key: &(RenderId, usize)) {
        self.lru.retain(|k| k != key);
        if let Some((_, bytes)) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
            self.eviction_count = self.eviction_count.saturating_add(1);
        }
    }

    fn touch(&mut self, key: &(RenderId, usize)) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            if let Some(k) = self.lru.remove(pos) {
                self.lru.push_back(k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_engine::budget::{BudgetReject, InflightBudget};
    use crate::image_engine::loader::FileVersion;
    use std::path::PathBuf;

    fn test_key(name: &str) -> LoadKey {
        LoadKey {
            path: PathBuf::from(name),
            version: FileVersion {
                len: 100,
                modified_nanos: 1,
            },
        }
    }

    fn dummy_loaded(name: &str, bytes: usize) -> LoadedImage {
        let side = ((bytes / 4) as f64).sqrt().ceil().max(1.0) as u32;
        let rgba = RgbaImage::new(side, side);
        let actual_bytes = rgba.as_raw().len();
        LoadedImage {
            metadata: ImageMetadata {
                path: PathBuf::from(name),
                file_name: name.to_string(),
                file_size: actual_bytes as u64,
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
            estimated_bytes: actual_bytes,
        }
    }

    #[test]
    fn test_p1_01_cache_strict_single_and_cumulative_budget() {
        // Small cache budget: max 4 entries, max 20,000 bytes
        let mut cache = ImageCache::new(4, 20_000);

        // Single oversized entry (40,000 bytes > 20,000) MUST NOT be cached
        let huge = dummy_loaded("huge.png", 40_000);
        let evicted = cache.insert(test_key("huge.png"), huge);
        assert!(evicted.is_empty());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);

        // Cumulative insertions: each ~9,000 bytes -> at most 2 fit inside 20,000 bytes
        let ka = test_key("a.png");
        let kb = test_key("b.png");
        let kc = test_key("c.png");
        let ev1 = cache.insert(ka.clone(), dummy_loaded("a.png", 9_000));
        assert!(ev1.is_empty());
        let ev2 = cache.insert(kb.clone(), dummy_loaded("b.png", 9_000));
        assert!(ev2.is_empty());
        assert!(cache.total_bytes() <= 20_000);

        // Inserting c evicts oldest (a) and keeps total strictly <= 20,000
        let ev3 = cache.insert(kc.clone(), dummy_loaded("c.png", 9_000));
        assert_eq!(ev3.len(), 1);
        assert!(!cache.contains_key(&ka));
        assert!(cache.contains_key(&kb));
        assert!(cache.contains_key(&kc));
        assert!(cache.total_bytes() <= 20_000);
    }

    #[test]
    fn test_p1_01_inflight_budget_concurrency_prefetch_and_raii_release() {
        let budget = DecodeBudget {
            max_inflight_bytes: 10_000,
            max_concurrent_decodes: 2,
            max_concurrent_prefetches: 1,
            max_prefetch_entry_bytes: 5_000,
            ..DecodeBudget::default()
        };
        let tracker = InflightBudget::new(budget);

        // Oversized prefetch rejected immediately
        assert_eq!(
            tracker.try_acquire(DecodeRole::Prefetch, 6_000).err(),
            Some(BudgetReject::SingleEntryTooLarge)
        );

        // Acquire 1 foreground (6,000) + 1 prefetch (4,000) = 10,000 bytes, 2 concurrent
        let p_fg = tracker.try_acquire(DecodeRole::Foreground, 6_000).unwrap();
        let p_pf = tracker.try_acquire(DecodeRole::Prefetch, 4_000).unwrap();
        let snap = tracker.snapshot();
        assert_eq!(snap.active_count, 2);
        assert_eq!(snap.prefetch_count, 1);
        assert_eq!(snap.active_bytes, 10_000);
        assert_eq!(snap.peak_bytes, 10_000);

        // Second prefetch blocked by prefetch concurrency limit
        assert_eq!(
            tracker.try_acquire(DecodeRole::Prefetch, 1_000).err(),
            Some(BudgetReject::PrefetchLimit)
        );
        // Extra foreground blocked by global concurrency limit
        assert_eq!(
            tracker.try_acquire(DecodeRole::Foreground, 1_000).err(),
            Some(BudgetReject::ConcurrencyLimit)
        );

        // Simulate cancellation / error by dropping both permits -> releases 100% of resources
        drop(p_pf);
        assert_eq!(tracker.snapshot().active_bytes, 6_000);
        assert_eq!(tracker.snapshot().prefetch_count, 0);
        drop(p_fg);
        let final_snap = tracker.snapshot();
        assert_eq!(final_snap.active_count, 0);
        assert_eq!(final_snap.active_bytes, 0);
        assert_eq!(final_snap.peak_bytes, 10_000);
    }

    #[test]
    fn test_perf_03_zero_copy_arc_vec_and_dedup_pixel_accounting() {
        // 1024x1024 RGBA8 = 4 MiB buffer: wrapping Vec<u8> into Arc<Vec<u8>> must NOT copy pixels!
        let img = RgbaImage::new(1024, 1024);
        let expected_bytes = img.as_raw().len();
        let (frame, wrap_heap_peak) =
            crate::alloc_probe::measure_thread_heap_peak(|| RenderFrameData {
                width: 1024,
                height: 1024,
                rgba: Arc::new(img.into_raw()),
                delay_ms: 0,
            });
        assert!(
            wrap_heap_peak < 1024,
            "Arc::new(Vec<u8>) must perform zero full-frame pixel copy (got {wrap_heap_peak}B)"
        );

        let shared_render = Arc::new(RenderFrames::from_frames(vec![frame]));
        let loaded = LoadedImage {
            metadata: ImageMetadata {
                path: PathBuf::from("shared.png"),
                file_name: "shared.png".to_string(),
                file_size: expected_bytes as u64,
                format_name: "PNG".to_string(),
                width: 1024,
                height: 1024,
                render_width: 1024,
                render_height: 1024,
                frame_count: 1,
                is_animated: false,
                has_alpha: false,
                modified_time: None,
                exif: None,
                preview_note: None,
            },
            frame_delays_ms: vec![0],
            base_render: shared_render.clone(),
            estimated_bytes: expected_bytes,
        };

        let mut cache = ImageCache::new(4, 32 * 1024 * 1024);
        cache.insert(test_key("shared.png"), loaded);
        // Active render shares exact same Arc<Vec<u8>> -> deduplicated bytes == 1x (NOT 2x!)
        assert_eq!(
            cache.dedup_pixel_bytes(Some(&shared_render)),
            expected_bytes
        );
    }

    #[test]
    fn test_perf_03_gpu_texture_lru_budget_protects_current_frame_and_bounds_anim_frames() {
        let mut gpu: GpuTextureCache<u32> = GpuTextureCache::new(10_000, 3);
        let r1 = RenderId::next();
        let r2 = RenderId::next();
        let r3 = RenderId::next();

        gpu.insert_with_protection((r1, 0), 1, 6_000, (r1, 0), None);
        gpu.insert_with_protection((r2, 0), 2, 6_000, (r2, 0), None);
        // r1 evicted to stay within 10_000 soft budget, r2 kept
        assert!(gpu.get_and_touch(&(r1, 0)).is_none());
        assert_eq!(gpu.get_and_touch(&(r2, 0)), Some(&2));
        assert_eq!(gpu.stats().total_bytes, 6_000);

        // Single oversized frame (25_000 > soft budget 10_000): evicts r2, NEVER thrashes r3!
        gpu.insert_with_protection((r3, 0), 3, 25_000, (r3, 0), None);
        assert!(gpu.get_and_touch(&(r2, 0)).is_none());
        assert_eq!(gpu.get_and_touch(&(r3, 0)), Some(&3));
        assert_eq!(gpu.stats().entry_count, 1);

        // Animated 10-frame image with max_animated_frames = 3 -> retains at most 3 frames
        gpu.clear();
        let anim_id = RenderId::next();
        for f in 0..10usize {
            gpu.insert_with_protection(
                (anim_id, f),
                f as u32,
                1_000,
                (anim_id, f),
                Some((anim_id, f, 10)),
            );
            assert!(
                gpu.stats().entry_count <= 3,
                "animated GPU frames must stay <= 3, got {} at frame {f}",
                gpu.stats().entry_count
            );
        }
        assert!(gpu.get_and_touch(&(anim_id, 9)).is_some());
    }

    #[test]
    fn test_perf_03_1000_switch_cycle_cache_and_gpu_lru_stability() {
        // Simulate 1000 image switches cycling across 20 fixed images under strict CPU + GPU budgets
        let mut cpu_cache = ImageCache::new(6, 200_000);
        let mut gpu_cache: GpuTextureCache<usize> = GpuTextureCache::new(100_000, 4);
        let samples: Vec<(LoadKey, LoadedImage)> = (0..20)
            .map(|i| {
                let name = format!("img_{i:02}.png");
                (test_key(&name), dummy_loaded(&name, 25_000))
            })
            .collect();

        let mut peak_cpu_bytes = 0usize;
        let mut peak_gpu_bytes = 0usize;
        let mut peak_gpu_entries = 0usize;
        for step in 0..1000usize {
            let (ref k, ref item) = samples[step % samples.len()];
            let loaded = if let Some(hit) = cpu_cache.get_key(k) {
                hit
            } else {
                let evicted = cpu_cache.insert(k.clone(), item.clone());
                for rid in evicted {
                    gpu_cache.remove_render(rid);
                }
                item.clone()
            };
            let tex_key = (loaded.base_render.id, 0);
            if gpu_cache.get_and_touch(&tex_key).is_none() {
                gpu_cache.insert_with_protection(
                    tex_key,
                    step,
                    loaded.estimated_bytes,
                    tex_key,
                    None,
                );
            }
            peak_cpu_bytes = peak_cpu_bytes.max(cpu_cache.total_bytes());
            let gs = gpu_cache.stats();
            peak_gpu_bytes = peak_gpu_bytes.max(gs.total_bytes);
            peak_gpu_entries = peak_gpu_entries.max(gs.entry_count);
        }

        assert!(peak_cpu_bytes <= 200_000);
        assert!(peak_gpu_bytes <= 100_000);
        assert!(peak_gpu_entries <= 4);
        assert!(cpu_cache.len() <= 6);
    }

    #[test]
    fn test_perf_03_multiframe_gif_estimate_reserves_multiple_frames() {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame};
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lumina_perf03_anim_{unique}.gif"));
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut enc = GifEncoder::new(file);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for i in 0..10u8 {
                let mut img = RgbaImage::new(120, 90);
                for (x, y, px) in img.enumerate_pixels_mut() {
                    *px = image::Rgba([
                        ((x as u8).wrapping_add(i * 23)) ^ (y as u8),
                        ((y as u8).wrapping_mul(3)).wrapping_add(i * 17),
                        i.wrapping_mul(29),
                        255,
                    ]);
                }
                enc.encode_frame(Frame::from_parts(
                    img,
                    0,
                    0,
                    Delay::from_numer_denom_ms(40, 1),
                ))
                .unwrap();
            }
        }
        let single_frame_bytes = 120 * 90 * 4;
        let est = crate::image_engine::decode::estimate_decoded_frame_bytes(&path);
        let _ = std::fs::remove_file(&path);
        assert!(
            est >= single_frame_bytes * 4,
            "multi-frame GIF estimate ({est}) must reserve multiple frames (>={})",
            single_frame_bytes * 4
        );
    }
}
