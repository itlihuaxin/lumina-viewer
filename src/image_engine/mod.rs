pub mod decode;
pub mod metadata;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::RenderImage;
use image::{Delay, Frame};
use smallvec::SmallVec;

use crate::image_engine::decode::{
    DecodedFrame, DecodedImage, apply_transform, decode_image_file, rgba_to_bgra,
};
use crate::model::TransformState;

#[derive(Clone)]
pub struct LoadedImage {
    pub decoded: Arc<DecodedImage>,
    pub base_render: Arc<RenderImage>,
    pub estimated_bytes: usize,
}

impl LoadedImage {
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let decoded = decode_image_file(path)?;
        let base_render = build_render_image(&decoded.frames, TransformState::default());
        // Account for both RGBA source frames and BGRA GPU render frames
        let estimated_bytes = decoded.byte_size_estimate().saturating_mul(2);
        Ok(Self {
            decoded: Arc::new(decoded),
            base_render,
            estimated_bytes,
        })
    }
}

pub fn build_render_image(frames: &[DecodedFrame], transform: TransformState) -> Arc<RenderImage> {
    let mut gpui_frames: SmallVec<[Frame; 1]> = SmallVec::with_capacity(frames.len());
    for frame in frames {
        let bgra = if transform.is_identity() {
            rgba_to_bgra(&frame.rgba)
        } else {
            let transformed = apply_transform(&frame.rgba, transform);
            rgba_to_bgra(&transformed)
        };
        let delay = Delay::from_numer_denom_ms(frame.delay_ms.max(16), 1);
        gpui_frames.push(Frame::from_parts(bgra, 0, 0, delay));
    }
    Arc::new(RenderImage::new(gpui_frames))
}

pub struct ImageCache {
    entries: HashMap<PathBuf, LoadedImage>,
    order: VecDeque<PathBuf>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for ImageCache {
    fn default() -> Self {
        Self::new(10, 384 * 1024 * 1024)
    }
}

impl ImageCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries: max_entries.max(2),
            max_bytes: max_bytes.max(32 * 1024 * 1024),
        }
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }

    pub fn get(&mut self, path: &Path) -> Option<LoadedImage> {
        let item = self.entries.get(path)?.clone();
        self.touch(path);
        Some(item)
    }

    /// Inserts an image and returns any evicted `Arc<RenderImage>` handles so GPUI can free GPU textures.
    pub fn insert(&mut self, path: PathBuf, item: LoadedImage) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        if let Some(old) = self.entries.remove(&path) {
            self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
            self.order.retain(|p| p != &path);
            evicted.push(old.base_render);
        }

        self.total_bytes = self.total_bytes.saturating_add(item.estimated_bytes);
        self.entries.insert(path.clone(), item);
        self.order.push_back(path.clone());

        while self.entries.len() > 1
            && (self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes)
        {
            if let Some(oldest) = self.order.pop_front() {
                if oldest == path {
                    self.order.push_back(oldest);
                    break;
                }
                if let Some(old) = self.entries.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
                    evicted.push(old.base_render);
                }
            } else {
                break;
            }
        }
        evicted
    }

    pub fn remove(&mut self, path: &Path) -> Option<Arc<RenderImage>> {
        self.order.retain(|p| p != path);
        let old = self.entries.remove(path)?;
        self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
        Some(old.base_render)
    }

    fn touch(&mut self, path: &Path) {
        if let Some(pos) = self.order.iter().position(|p| p == path) {
            if let Some(p) = self.order.remove(pos) {
                self.order.push_back(p);
            }
        }
    }
}
