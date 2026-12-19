pub mod budget;
pub mod decode;
pub mod loader;
pub mod metadata;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

use gpui::RenderImage;
use image::{Delay, Frame, RgbaImage};
use smallvec::SmallVec;

use crate::image_engine::budget::{DecodeBudget, DecodeRole};
use crate::image_engine::decode::{
    apply_transform, bgra_bytes_to_rgba, decode_image_file_with_budget, swap_rb_in_place,
};
use crate::image_engine::loader::LoadKey;
use crate::model::{ImageMetadata, TransformState};

pub const PREFETCH_BUDGET_SKIP_PREFIX: &str = "__PREFETCH_BUDGET_SKIP__:";

/// Holds a single BGRA pixel representation inside `base_render` (eliminating permanent
/// duplicate RGBA + BGRA frame buffers in RAM).
#[derive(Clone)]
pub struct LoadedImage {
    pub metadata: ImageMetadata,
    pub frame_delays_ms: Vec<u32>,
    pub base_render: Arc<RenderImage>,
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
        let decoded = decode_image_file_with_budget(path, budget, role)?;
        let estimated_bytes = decoded.byte_size_estimate();
        let metadata = decoded.metadata;

        let mut frame_delays_ms = Vec::with_capacity(decoded.frames.len());
        let mut gpui_frames: SmallVec<[Frame; 1]> = SmallVec::with_capacity(decoded.frames.len());

        // Move each decoded frame IN-PLACE into BGRA RenderImage (0 duplicate pixel copies!)
        for mut frame in decoded.frames {
            frame_delays_ms.push(frame.delay_ms);
            swap_rb_in_place(&mut frame.rgba);
            let delay = Delay::from_numer_denom_ms(frame.delay_ms.max(16), 1);
            gpui_frames.push(Frame::from_parts(frame.rgba, 0, 0, delay));
        }

        Ok(Self {
            metadata,
            frame_delays_ms,
            base_render: Arc::new(RenderImage::new(gpui_frames)),
            estimated_bytes,
        })
    }
}

/// Builds a transformed `RenderImage` directly from the BGRA frames stored in `base`.
/// Rotation & flip operations are channel-order-agnostic, so no extra RGBA conversion is needed.
pub fn build_transformed_render(
    base: &RenderImage,
    delays_ms: &[u32],
    transform: TransformState,
) -> Arc<RenderImage> {
    let count = base.frame_count();
    let mut gpui_frames: SmallVec<[Frame; 1]> = SmallVec::with_capacity(count);
    for idx in 0..count {
        let sz = base.size(idx);
        let w = sz.width.0.max(0) as u32;
        let h = sz.height.0.max(0) as u32;
        let Some(bytes) = base.as_bytes(idx) else {
            continue;
        };
        let Some(bgra) = RgbaImage::from_raw(w, h, bytes.to_vec()) else {
            continue;
        };
        let transformed = apply_transform(&bgra, transform);
        let delay_ms = delays_ms.get(idx).copied().unwrap_or(100).max(16);
        gpui_frames.push(Frame::from_parts(
            transformed,
            0,
            0,
            Delay::from_numer_denom_ms(delay_ms, 1),
        ));
    }
    Arc::new(RenderImage::new(gpui_frames))
}

/// Extracts a single frame as straight RGBA bytes (on demand, e.g. for Windows clipboard copy),
/// applying `transform` if non-identity.
pub fn extract_frame_rgba(
    base: &RenderImage,
    frame_index: usize,
    transform: TransformState,
) -> Option<(u32, u32, Vec<u8>)> {
    let idx = frame_index.min(base.frame_count().saturating_sub(1));
    let sz = base.size(idx);
    let w = sz.width.0.max(0) as u32;
    let h = sz.height.0.max(0) as u32;
    let bytes = base.as_bytes(idx)?;
    if transform.is_identity() {
        Some((w, h, bgra_bytes_to_rgba(bytes)))
    } else {
        let bgra = RgbaImage::from_raw(w, h, bytes.to_vec())?;
        let transformed = apply_transform(&bgra, transform);
        let (tw, th) = transformed.dimensions();
        Some((tw, th, bgra_bytes_to_rgba(transformed.as_raw())))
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
    pub fn insert(&mut self, key: LoadKey, item: LoadedImage) -> Vec<Arc<RenderImage>> {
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
                    evicted.push(old.base_render);
                }
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(item.estimated_bytes);
        self.entries.insert(key.clone(), item);
        self.order.push_back(key);
        evicted
    }

    pub fn remove_path(&mut self, path: &Path) -> Vec<Arc<RenderImage>> {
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
                removed.push(old.base_render);
            }
        }
        removed
    }

    /// Clears all cached entries (e.g. when entering standby) and returns their `RenderImage`
    /// handles so GPUI can release GPU VRAM immediately.
    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.order.clear();
        self.total_bytes = 0;
        self.entries
            .drain()
            .map(|(_, item)| item.base_render)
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
        let frame = Frame::from_parts(rgba, 0, 0, Delay::from_numer_denom_ms(16, 1));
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
            base_render: Arc::new(RenderImage::new(smallvec::smallvec![frame])),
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
}
