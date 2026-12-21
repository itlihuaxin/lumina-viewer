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
    FitWidth,
    ActualSize,
    FreeZoom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState {
    /// Physical screen pixels per source image pixel (`1.0` == crisp physical 1:1 at any DPI).
    pub zoom: f32,
    /// Dynamic lower zoom bound (`<= 0.05`) so images whose fit zoom is `< 5%` zoom continuously
    /// from their true fit scale without jumping on the first wheel notch (UX-01).
    pub min_zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub fit_mode: FitMode,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            min_zoom: Self::MANUAL_MIN_ZOOM,
            pan_x: 0.0,
            pan_y: 0.0,
            fit_mode: FitMode::FitToWindow,
        }
    }
}

impl ViewportState {
    pub const MANUAL_MIN_ZOOM: f32 = 0.05;
    pub const ABS_MIN_ZOOM: f32 = 0.001;
    pub const MAX_ZOOM: f32 = 32.0;

    /// Returns `true` for tall vertical screenshots / long web captures (`h / w >= 2.5`).
    pub fn is_long_vertical_image(img_w: u32, img_h: u32) -> bool {
        img_w > 0 && (img_h as f32) >= (img_w as f32) * 2.5
    }

    /// Computes a physical-pixel fit-to-window zoom ratio (`1.0` = 1 physical pixel per image px).
    /// Allows zoom below 5% (down to 0.1%) so ultra-tall or ultra-wide images stay 100% visible.
    pub fn compute_fit_zoom_dpi(
        img_w: f32,
        img_h: f32,
        view_w_logical: f32,
        view_h_logical: f32,
        pixels_per_point: f32,
    ) -> f32 {
        let ppp = pixels_per_point.max(0.5);
        if img_w <= 0.0 || img_h <= 0.0 || view_w_logical <= 0.0 || view_h_logical <= 0.0 {
            return 1.0;
        }
        let pad_w_phys = (view_w_logical - 24.0).max(64.0) * ppp;
        let pad_h_phys = (view_h_logical - 24.0).max(64.0) * ppp;
        let fit = (pad_w_phys / img_w).min(pad_h_phys / img_h);
        fit.min(1.0).clamp(Self::ABS_MIN_ZOOM, Self::MAX_ZOOM)
    }

    #[allow(dead_code)]
    pub fn compute_fit_zoom(img_w: f32, img_h: f32, view_w: f32, view_h: f32) -> f32 {
        Self::compute_fit_zoom_dpi(img_w, img_h, view_w, view_h, 1.0)
    }

    /// Computes physical-pixel fit-to-width zoom for long vertical screenshots.
    pub fn compute_fit_width_zoom_dpi(
        img_w: f32,
        view_w_logical: f32,
        pixels_per_point: f32,
    ) -> f32 {
        let ppp = pixels_per_point.max(0.5);
        if img_w <= 0.0 || view_w_logical <= 0.0 {
            return 1.0;
        }
        let pad_w_phys = (view_w_logical - 48.0).max(64.0) * ppp;
        (pad_w_phys / img_w)
            .min(1.0)
            .clamp(Self::ABS_MIN_ZOOM, Self::MAX_ZOOM)
    }

    /// Converts physical-pixel zoom to logical draw dimensions in egui points.
    pub fn draw_size_logical(&self, img_w: f32, img_h: f32, pixels_per_point: f32) -> (f32, f32) {
        let ppp = pixels_per_point.max(0.5);
        ((img_w * self.zoom) / ppp, (img_h * self.zoom) / ppp)
    }

    /// Computes the pixel-aligned top-left logical position so 1:1 images align cleanly to
    /// physical screen pixel boundaries at 100%, 125%, 150%, and 200% DPI (UX-01).
    pub fn aligned_image_min_logical(
        center_x: f32,
        center_y: f32,
        draw_w_logical: f32,
        draw_h_logical: f32,
        pixels_per_point: f32,
    ) -> (f32, f32) {
        let ppp = pixels_per_point.max(0.5);
        let raw_x = center_x - draw_w_logical * 0.5;
        let raw_y = center_y - draw_h_logical * 0.5;
        ((raw_x * ppp).round() / ppp, (raw_y * ppp).round() / ppp)
    }

    fn effective_min_for_fit(fit_zoom: f32) -> f32 {
        Self::MANUAL_MIN_ZOOM.min(fit_zoom).max(Self::ABS_MIN_ZOOM)
    }

    pub fn set_fit_dpi(
        &mut self,
        img_w: f32,
        img_h: f32,
        view_w_logical: f32,
        view_h_logical: f32,
        pixels_per_point: f32,
    ) {
        let fit = Self::compute_fit_zoom_dpi(
            img_w,
            img_h,
            view_w_logical,
            view_h_logical,
            pixels_per_point,
        );
        self.fit_mode = FitMode::FitToWindow;
        self.zoom = fit;
        self.min_zoom = Self::effective_min_for_fit(fit);
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    /// Activates long-screenshot "Fit Width + Vertical Scroll" mode, aligned cleanly at the top
    /// below the 44px titlebar.
    pub fn set_fit_width_dpi(
        &mut self,
        img_w: f32,
        img_h: f32,
        view_w_logical: f32,
        view_h_logical: f32,
        pixels_per_point: f32,
    ) {
        let fit_all = Self::compute_fit_zoom_dpi(
            img_w,
            img_h,
            view_w_logical,
            view_h_logical,
            pixels_per_point,
        );
        let fit_w = Self::compute_fit_width_zoom_dpi(img_w, view_w_logical, pixels_per_point);
        self.fit_mode = FitMode::FitWidth;
        self.zoom = fit_w;
        self.min_zoom = Self::effective_min_for_fit(fit_all);
        self.pan_x = 0.0;
        let (_, draw_h) = self.draw_size_logical(img_w, img_h, pixels_per_point);
        let top_margin = 52.0;
        let bottom_margin = 64.0;
        if draw_h + top_margin + bottom_margin > view_h_logical {
            // Place top edge of image at `top_margin` from viewport top
            self.pan_y = (draw_h * 0.5 + top_margin) - view_h_logical * 0.5;
        } else {
            self.pan_y = 0.0;
        }
    }

    /// Scrolls vertically while in `FitMode::FitWidth`, clamping strictly to top and bottom edges.
    pub fn scroll_vertical_fit_width(
        &mut self,
        delta_y_logical: f32,
        img_h: f32,
        view_h_logical: f32,
        pixels_per_point: f32,
    ) {
        let (_, draw_h) = self.draw_size_logical(1.0, img_h, pixels_per_point);
        let top_margin = 52.0;
        let bottom_margin = 64.0;
        if draw_h + top_margin + bottom_margin <= view_h_logical {
            self.pan_y = 0.0;
            return;
        }
        let max_pan_y = (draw_h * 0.5 + top_margin) - view_h_logical * 0.5;
        let min_pan_y = view_h_logical * 0.5 - (draw_h * 0.5 + bottom_margin);
        self.pan_y = (self.pan_y + delta_y_logical).clamp(min_pan_y, max_pan_y);
    }

    pub fn set_actual_size(&mut self) {
        self.fit_mode = FitMode::ActualSize;
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn sync_fit_if_needed_dpi(
        &mut self,
        img_w: f32,
        img_h: f32,
        view_w_logical: f32,
        view_h_logical: f32,
        pixels_per_point: f32,
    ) {
        let fit_all = Self::compute_fit_zoom_dpi(
            img_w,
            img_h,
            view_w_logical,
            view_h_logical,
            pixels_per_point,
        );
        self.min_zoom = Self::effective_min_for_fit(fit_all);
        match self.fit_mode {
            FitMode::FitToWindow => {
                self.zoom = fit_all;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
            }
            FitMode::FitWidth => {
                self.zoom =
                    Self::compute_fit_width_zoom_dpi(img_w, view_w_logical, pixels_per_point);
                self.pan_x = 0.0;
                self.scroll_vertical_fit_width(0.0, img_h, view_h_logical, pixels_per_point);
            }
            FitMode::ActualSize | FitMode::FreeZoom => {}
        }
    }

    /// Zooms smoothly keeping the pixel under `(cursor_rel_x, cursor_rel_y)` stationary.
    /// Coordinates are logical points relative to the viewport center.
    /// Starts continuously from the current zoom (even if `< 5%`) to avoid first-notch jumps!
    pub fn zoom_around_cursor(&mut self, factor: f32, cursor_rel_x: f32, cursor_rel_y: f32) {
        let lower = self
            .min_zoom
            .clamp(Self::ABS_MIN_ZOOM, Self::MANUAL_MIN_ZOOM);
        let old_zoom = self.zoom.max(lower);
        let new_zoom = (old_zoom * factor).clamp(lower, Self::MAX_ZOOM);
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
        if matches!(self.fit_mode, FitMode::FitToWindow | FitMode::FitWidth) {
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
        if matches!(self.fit_mode, FitMode::FitToWindow | FitMode::FitWidth) {
            return;
        }
        // Viewport center relative to image center in old screen space is (-pan_x, -pan_y)
        let (img_x, img_y) = old_transform.inverse_vec(-self.pan_x, -self.pan_y);
        let (new_sx, new_sy) = new_transform.forward_vec(img_x, img_y);
        self.pan_x = -new_sx;
        self.pan_y = -new_sy;
    }

    #[allow(dead_code)]
    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round().max(1.0) as u32
    }

    pub fn zoom_percent_label(&self) -> String {
        let pct = self.zoom * 100.0;
        if pct < 9.95 {
            format!("{pct:.1}%")
        } else {
            format!("{}%", pct.round() as u32)
        }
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
            min_zoom: ViewportState::MANUAL_MIN_ZOOM,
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

    #[test]
    fn test_ux_01_physical_dpi_100_125_150_200_and_cross_monitor() {
        let img_w = 1200.0;
        let img_h = 800.0;
        let view_w = 1000.0;
        let view_h = 700.0;

        for ppp in [1.0_f32, 1.25, 1.5, 2.0] {
            // 1. At ActualSize (100%), logical size * ppp MUST equal exact physical image pixels!
            let mut vp = ViewportState::default();
            vp.set_actual_size();
            let (dw, dh) = vp.draw_size_logical(img_w, img_h, ppp);
            assert!(
                (dw * ppp - img_w).abs() < 1e-3,
                "1:1 phys width at ppp={ppp}"
            );
            assert!(
                (dh * ppp - img_h).abs() < 1e-3,
                "1:1 phys height at ppp={ppp}"
            );
            assert_eq!(vp.zoom_percent_label(), "100%");

            // Physical pixel boundary alignment at 1:1
            let (mx, my) = ViewportState::aligned_image_min_logical(500.3, 350.7, dw, dh, ppp);
            assert!(((mx * ppp) - (mx * ppp).round()).abs() < 1e-4);
            assert!(((my * ppp) - (my * ppp).round()).abs() < 1e-4);

            // 2. Fit-to-window uses physical pixel viewport
            vp.set_fit_dpi(img_w, img_h, view_w, view_h, ppp);
            let (fw, fh) = vp.draw_size_logical(img_w, img_h, ppp);
            assert!(
                fw <= view_w - 23.9,
                "fit logical width inside padded view at ppp={ppp}"
            );
            assert!(
                fh <= view_h - 23.9,
                "fit logical height inside padded view at ppp={ppp}"
            );

            // 3. Cursor-anchored zoom keeps image point locked under cursor at every DPI
            let cursor_x = 135.0;
            let cursor_y = -60.0;
            let before_x = (cursor_x - vp.pan_x) * ppp / vp.zoom;
            let before_y = (cursor_y - vp.pan_y) * ppp / vp.zoom;
            vp.zoom_around_cursor(1.5, cursor_x, cursor_y);
            let after_x = (cursor_x - vp.pan_x) * ppp / vp.zoom;
            let after_y = (cursor_y - vp.pan_y) * ppp / vp.zoom;
            assert!(
                (before_x - after_x).abs() < 1e-2,
                "cursor anchor x at ppp={ppp}"
            );
            assert!(
                (before_y - after_y).abs() < 1e-2,
                "cursor anchor y at ppp={ppp}"
            );
        }

        // 4. Cross-monitor DPI drag (1.0 -> 1.5 -> 2.0) + 90-deg rotated fit recomputation
        let mut vp = ViewportState::default();
        vp.set_fit_dpi(2000.0, 1000.0, 1024.0, 724.0, 1.0);
        let z_100 = vp.zoom;
        vp.sync_fit_if_needed_dpi(2000.0, 1000.0, 1024.0, 724.0, 1.5);
        assert!(
            vp.zoom > z_100,
            "150% DPI has 1.5x more physical pixels -> higher fit ratio"
        );
        // After 90 deg rotation (1000x2000) in 1024x724 @ 150% DPI (1500x1050 phys): fit = 1050/2000 = 0.525
        vp.sync_fit_if_needed_dpi(1000.0, 2000.0, 1024.0, 724.0, 1.5);
        assert!((vp.zoom - 0.525).abs() < 0.01);
    }

    #[test]
    fn test_ux_01_sub_5_percent_ultra_tall_fit_and_continuous_zoom_no_jump() {
        // Ultra-tall 800x20000 screenshot in 1200x700 viewport at 100% DPI -> fit zoom ~3.38% (< 5%!)
        let mut vp = ViewportState::default();
        vp.set_fit_dpi(800.0, 20000.0, 1200.0, 700.0, 1.0);
        assert!(vp.zoom < 0.05, "expected fit zoom < 5%, got {}", vp.zoom);
        let (dw, dh) = vp.draw_size_logical(800.0, 20000.0, 1.0);
        // All 4 edges strictly fit inside viewport!
        assert!(dw <= 1200.0 - 24.0 + 0.1);
        assert!(dh <= 700.0 - 24.0 + 0.1);
        assert!(vp.zoom_percent_label().contains('.'));

        // First wheel zoom-in notch MUST start continuously from ~3.38% (NOT jump to 5%!)
        let before = vp.zoom;
        vp.zoom_around_cursor(1.15, 0.0, 0.0);
        assert!(
            (vp.zoom / before - 1.15).abs() < 1e-4,
            "first manual zoom must step continuously from {before} -> {} (got {})",
            before * 1.15,
            vp.zoom
        );
        assert!(vp.zoom < 0.05);
    }

    #[test]
    fn test_ux_01_fit_width_top_aligned_and_clamped_vertical_scroll() {
        assert!(ViewportState::is_long_vertical_image(800, 20000));
        assert!(!ViewportState::is_long_vertical_image(1600, 1200));

        let mut vp = ViewportState::default();
        vp.set_fit_width_dpi(800.0, 20000.0, 1000.0, 800.0, 1.5);
        assert_eq!(vp.fit_mode, FitMode::FitWidth);
        let (_, draw_h) = vp.draw_size_logical(800.0, 20000.0, 1.5);
        let top_edge = 800.0 * 0.5 + vp.pan_y - draw_h * 0.5;
        assert!(
            (top_edge - 52.0).abs() < 1e-2,
            "FitWidth must start aligned at top margin"
        );

        // Scrolling upward past top stays clamped at top
        let top_pan = vp.pan_y;
        vp.scroll_vertical_fit_width(500.0, 20000.0, 800.0, 1.5);
        assert!((vp.pan_y - top_pan).abs() < 1e-2);

        // Scrolling downward moves down smoothly and clamps at bottom
        vp.scroll_vertical_fit_width(-100_000.0, 20000.0, 800.0, 1.5);
        let bottom_edge = 800.0 * 0.5 + vp.pan_y + draw_h * 0.5;
        assert!((bottom_edge - (800.0 - 64.0)).abs() < 1e-2);
    }
}
