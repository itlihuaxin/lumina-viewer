pub mod session;

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub fn rotate_cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn rotate_ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransformState {
    pub rotation: Rotation,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl TransformState {
    pub fn is_identity(self) -> bool {
        self.rotation == Rotation::Deg0 && !self.flip_h && !self.flip_v
    }

    pub fn effective_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.rotation.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Maps a centered source-image vector `(x, y)` (x right, y down) into centered screen space
    /// using the exact `apply_transform` semantics: rotate CW first, then `flip_h`, then `flip_v`.
    pub fn forward_vec(self, x: f32, y: f32) -> (f32, f32) {
        let (mut rx, mut ry) = match self.rotation {
            Rotation::Deg0 => (x, y),
            Rotation::Deg90 => (-y, x),
            Rotation::Deg180 => (-x, -y),
            Rotation::Deg270 => (y, -x),
        };
        if self.flip_h {
            rx = -rx;
        }
        if self.flip_v {
            ry = -ry;
        }
        (rx, ry)
    }

    /// Exact inverse of `forward_vec`: maps a centered screen vector `(sx, sy)` back into
    /// centered source-texture space (undo `flip_v`, undo `flip_h`, undo rotation).
    pub fn inverse_vec(self, sx: f32, sy: f32) -> (f32, f32) {
        let x1 = if self.flip_h { -sx } else { sx };
        let y1 = if self.flip_v { -sy } else { sy };
        match self.rotation {
            Rotation::Deg0 => (x1, y1),
            Rotation::Deg90 => (y1, -x1),
            Rotation::Deg180 => (-x1, -y1),
            Rotation::Deg270 => (-y1, x1),
        }
    }

    /// Computes source texture UV `(u, v) ∈ [0, 1]²` corresponding to screen-space corner `(sx, sy)`.
    pub fn uv_for_screen_point(self, sx: f32, sy: f32) -> (f32, f32) {
        let (ux, uy) = self.inverse_vec(sx - 0.5, sy - 0.5);
        (ux + 0.5, uy + 0.5)
    }

    /// Source texture UVs for fixed screen quad corners `[TL(0,0), TR(1,0), BR(1,1), BL(0,1)]`.
    pub fn uv_corners(self) -> [(f32, f32); 4] {
        [
            self.uv_for_screen_point(0.0, 0.0),
            self.uv_for_screen_point(1.0, 0.0),
            self.uv_for_screen_point(1.0, 1.0),
            self.uv_for_screen_point(0.0, 1.0),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FitMode {
    #[default]
    FitToWindow,
    ActualSize,
    FreeZoom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState {
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub fit_mode: FitMode,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            fit_mode: FitMode::FitToWindow,
        }
    }
}

impl ViewportState {
    pub const MIN_ZOOM: f32 = 0.05;
    pub const MAX_ZOOM: f32 = 32.0;

    /// Computes a clean fit-to-window zoom ratio.
    /// Small images stay at 1:1 (<= 1.0) so icons/screenshots are not blurred by upscaling.
    pub fn compute_fit_zoom(img_w: f32, img_h: f32, view_w: f32, view_h: f32) -> f32 {
        if img_w <= 0.0 || img_h <= 0.0 || view_w <= 0.0 || view_h <= 0.0 {
            return 1.0;
        }
        let pad_w = (view_w - 24.0).max(64.0);
        let pad_h = (view_h - 24.0).max(64.0);
        let fit = (pad_w / img_w).min(pad_h / img_h);
        fit.min(1.0).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM)
    }

    pub fn set_fit(&mut self, img_w: f32, img_h: f32, view_w: f32, view_h: f32) {
        self.fit_mode = FitMode::FitToWindow;
        self.zoom = Self::compute_fit_zoom(img_w, img_h, view_w, view_h);
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn set_actual_size(&mut self) {
        self.fit_mode = FitMode::ActualSize;
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn sync_fit_if_needed(&mut self, img_w: f32, img_h: f32, view_w: f32, view_h: f32) {
        if self.fit_mode == FitMode::FitToWindow {
            self.zoom = Self::compute_fit_zoom(img_w, img_h, view_w, view_h);
            self.pan_x = 0.0;
            self.pan_y = 0.0;
        }
    }

    /// Zooms smoothly keeping the pixel under `(cursor_rel_x, cursor_rel_y)` stationary.
    /// Coordinates are relative to the viewport center.
    pub fn zoom_around_cursor(&mut self, factor: f32, cursor_rel_x: f32, cursor_rel_y: f32) {
        let old_zoom = self.zoom.max(Self::MIN_ZOOM);
        let new_zoom = (old_zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        if (new_zoom - old_zoom).abs() < f32::EPSILON {
            return;
        }
        let ratio = new_zoom / old_zoom;
        self.pan_x = cursor_rel_x - (cursor_rel_x - self.pan_x) * ratio;
        self.pan_y = cursor_rel_y - (cursor_rel_y - self.pan_y) * ratio;
        self.zoom = new_zoom;
        self.fit_mode = FitMode::FreeZoom;
    }

    pub fn zoom_step(&mut self, zoom_in: bool) {
        let factor = if zoom_in { 1.25 } else { 1.0 / 1.25 };
        self.zoom_around_cursor(factor, 0.0, 0.0);
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan_x += dx;
        self.pan_y += dy;
        if self.fit_mode == FitMode::FitToWindow {
            self.fit_mode = FitMode::FreeZoom;
        }
    }

    /// Transforms manual pan offset when rotating/flipping so the exact image location currently
    /// centered in the user's viewport remains locked in place.
    pub fn adjust_pan_for_transform_change(
        &mut self,
        old_transform: TransformState,
        new_transform: TransformState,
    ) {
        if self.fit_mode == FitMode::FitToWindow {
            return;
        }
        // Viewport center relative to image center in old screen space is (-pan_x, -pan_y)
        let (img_x, img_y) = old_transform.inverse_vec(-self.pan_x, -self.pan_y);
        let (new_sx, new_sy) = new_transform.forward_vec(img_x, img_y);
        self.pan_x = -new_sx;
        self.pan_y = -new_sy;
    }

    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round().max(1.0) as u32
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExifSummary {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub date_taken: Option<String>,
    pub exposure_time: Option<String>,
    pub f_number: Option<String>,
    pub iso: Option<String>,
    pub focal_length: Option<String>,
    pub software: Option<String>,
    pub color_space: Option<String>,
    pub orientation: Option<u32>,
}

impl ExifSummary {
    pub fn is_empty(&self) -> bool {
        self.camera_make.is_none()
            && self.camera_model.is_none()
            && self.lens_model.is_none()
            && self.date_taken.is_none()
            && self.exposure_time.is_none()
            && self.f_number.is_none()
            && self.iso.is_none()
            && self.focal_length.is_none()
            && self.software.is_none()
            && self.color_space.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct ImageMetadata {
    pub path: PathBuf,
    pub file_name: String,
    pub file_size: u64,
    pub format_name: String,
    pub width: u32,
    pub height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub frame_count: usize,
    pub is_animated: bool,
    pub has_alpha: bool,
    pub modified_time: Option<String>,
    pub exif: Option<ExifSummary>,
    pub preview_note: Option<String>,
}

impl ImageMetadata {
    pub fn human_file_size(&self) -> String {
        format_bytes(self.file_size)
    }

    pub fn megapixels(&self) -> String {
        let mp = (self.width as f64 * self.height as f64) / 1_000_000.0;
        if mp >= 0.1 {
            format!("{mp:.2} MP")
        } else {
            format!("{} px", self.width as u64 * self.height as u64)
        }
    }

    pub fn aspect_ratio_label(&self) -> String {
        if self.width == 0 || self.height == 0 {
            return "-".to_string();
        }
        let g = gcd(self.width, self.height);
        let rw = self.width / g;
        let rh = self.height / g;
        if rw <= 32 && rh <= 32 {
            format!("{rw}:{rh}")
        } else {
            format!("{:.2}:1", self.width as f64 / self.height as f64)
        }
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fit_zoom_downscales_large_and_caps_small() {
        let z_large = ViewportState::compute_fit_zoom(4000.0, 2000.0, 1024.0, 624.0);
        assert!((z_large - 0.25).abs() < 0.001);

        let z_small = ViewportState::compute_fit_zoom(128.0, 128.0, 1000.0, 800.0);
        assert!((z_small - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_cursor_anchored_zoom_keeps_point_stable() {
        let mut vp = ViewportState {
            zoom: 1.0,
            pan_x: 20.0,
            pan_y: -10.0,
            fit_mode: FitMode::FreeZoom,
        };
        let cursor_x = 120.0;
        let cursor_y = 50.0;
        let img_before_x = (cursor_x - vp.pan_x) / vp.zoom;
        let img_before_y = (cursor_y - vp.pan_y) / vp.zoom;

        vp.zoom_around_cursor(2.0, cursor_x, cursor_y);

        let img_after_x = (cursor_x - vp.pan_x) / vp.zoom;
        let img_after_y = (cursor_y - vp.pan_y) / vp.zoom;
        assert!((img_before_x - img_after_x).abs() < 1e-4);
        assert!((img_before_y - img_after_y).abs() < 1e-4);
    }

    #[test]
    fn test_rotation_cycle() {
        let mut r = Rotation::Deg0;
        r = r.rotate_cw();
        assert_eq!(r, Rotation::Deg90);
        assert!(r.swaps_axes());
        r = r.rotate_ccw();
        assert_eq!(r, Rotation::Deg0);
        assert!(!r.swaps_axes());
    }
}
