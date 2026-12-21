use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{
    AnimationDecoder, ColorType, DynamicImage, GenericImageView, ImageDecoder, ImageError,
    ImageFormat, ImageReader, Limits, Rgba, RgbaImage, imageops,
};

use crate::image_engine::budget::{DecodeBudget, DecodeRole, compute_target_dimensions};
use crate::image_engine::metadata::{read_exif_summary_from_bytes, read_file_basic_info};
use crate::model::{ImageMetadata, Rotation, TransformState, format_bytes};

/// Structured memory accounting separating final retained pixels, in-flight reservation,
/// and peak live pixel memory during decode/resize/animation decoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct DecodeMemoryReport {
    pub retained_bytes: usize,
    pub inflight_reserved_bytes: usize,
    pub resize_workspace_bytes: usize,
    pub peak_pixel_bytes: usize,
}

#[derive(Clone)]
pub struct DecodedFrame {
    pub rgba: RgbaImage,
    pub delay_ms: u32,
}

#[derive(Clone)]
pub struct DecodedImage {
    pub frames: Vec<DecodedFrame>,
    pub metadata: ImageMetadata,
}

impl DecodedImage {
    pub fn byte_size_estimate(&self) -> usize {
        self.frames
            .iter()
            .map(|f| f.rgba.as_raw().len())
            .sum::<usize>()
    }
}

fn build_decode_limits(budget: &DecodeBudget) -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(budget.max_decode_peak_bytes as u64);
    limits
}

fn is_limit_error(err: &ImageError) -> bool {
    matches!(err, ImageError::Limits(_))
}

fn is_format_fallback_eligible(err: &ImageError) -> bool {
    matches!(
        err,
        ImageError::Unsupported(_) | ImageError::Decoding(_) | ImageError::Parameter(_)
    )
}

/// Opens a header-only `ImageDecoder` strictly enforcing `limits`.
/// Never falls back on `ImageError::Limits`; only retries with extension-inferred format when
/// magic-byte format detection fails, applying the EXACT same `limits` to the fallback reader.
fn open_limited_decoder<'a>(
    raw_bytes: &'a [u8],
    ext: &str,
    limits: &Limits,
) -> Result<(impl ImageDecoder + 'a, Option<ImageFormat>), ImageError> {
    let guessed = ImageReader::new(Cursor::new(raw_bytes)).with_guessed_format();
    match guessed {
        Ok(mut reader) => {
            let guessed_fmt = reader.format();
            reader.limits(limits.clone());
            match reader.into_decoder() {
                Ok(decoder) => Ok((decoder, guessed_fmt)),
                Err(err) if is_limit_error(&err) => Err(err),
                Err(err) if is_format_fallback_eligible(&err) => {
                    if let Some(ext_fmt) = ImageFormat::from_extension(ext) {
                        if Some(ext_fmt) != guessed_fmt {
                            let mut fb = ImageReader::with_format(Cursor::new(raw_bytes), ext_fmt);
                            fb.limits(limits.clone());
                            let dec = fb.into_decoder()?;
                            return Ok((dec, Some(ext_fmt)));
                        }
                    }
                    Err(err)
                }
                Err(err) => Err(err),
            }
        }
        Err(io_err) => {
            if let Some(ext_fmt) = ImageFormat::from_extension(ext) {
                let mut fb = ImageReader::with_format(Cursor::new(raw_bytes), ext_fmt);
                fb.limits(limits.clone());
                let dec = fb.into_decoder()?;
                return Ok((dec, Some(ext_fmt)));
            }
            Err(ImageError::IoError(io_err))
        }
    }
}

/// Fast header-only byte estimate (zero pixel allocation) accounting for actual decoder
/// bit depth (`decoder.total_bytes()`), multi-frame animated GIF/WebP containers, and final
/// RGBA8 bytes, used to reserve in-flight budget and skip oversized prefetch candidates.
pub fn estimate_decoded_frame_bytes(path: &Path) -> usize {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        return 1600 * 1600 * 4;
    }
    let file_len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if let Ok(reader) = ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        let fmt = reader.format();
        if let Ok(decoder) = reader.into_decoder() {
            let (w, h) = decoder.dimensions();
            let rgba_bytes = (w as u128).saturating_mul(h as u128).saturating_mul(4);
            let src_bytes = decoder.total_bytes() as u128;
            let mut est = src_bytes.max(rgba_bytes);
            // Multi-frame animation reservation: GIF and animated WebP store multiple frames in
            // memory; estimate conservative frame count from container size / animation header so
            // in-flight reservation does not under-account by an order of magnitude (PERF-03).
            if fmt == Some(ImageFormat::Gif) && rgba_bytes > 0 {
                // Estimate frames conservatively from compressed file length (at least 4 frames if >2KB)
                let est_frames = if file_len > 2048 {
                    ((file_len as u128) / (rgba_bytes / 16).max(512)).clamp(4, 32)
                } else {
                    1
                };
                est = est.max(rgba_bytes.saturating_mul(est_frames));
            } else if fmt == Some(ImageFormat::WebP) && rgba_bytes > 0 {
                if let Ok(f) = File::open(path) {
                    if let Ok(webp) = WebPDecoder::new(std::io::BufReader::new(f)) {
                        if webp.has_animation() {
                            let est_frames =
                                ((file_len as u128) / (rgba_bytes / 20).max(1024)).clamp(4, 32);
                            est = est.max(rgba_bytes.saturating_mul(est_frames));
                        }
                    }
                }
            }
            return (est.min(usize::MAX as u128) as usize).max(4096);
        }
    }
    if let Ok(reader) = ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        if let Ok((w, h)) = reader.into_dimensions() {
            return (w as usize)
                .saturating_mul(h as usize)
                .saturating_mul(4)
                .max(4096);
        }
    }
    (file_len as usize).saturating_mul(4).max(4096)
}

#[allow(dead_code)]
pub fn decode_image_file(path: &Path) -> Result<DecodedImage, String> {
    decode_image_file_with_budget(path, &DecodeBudget::default(), DecodeRole::Foreground)
}

pub fn decode_image_file_with_budget(
    path: &Path,
    budget: &DecodeBudget,
    role: DecodeRole,
) -> Result<DecodedImage, String> {
    decode_image_file_with_budget_report_prof(path, budget, role, 0).map(|(img, _)| img)
}

pub fn decode_image_file_with_budget_prof(
    path: &Path,
    budget: &DecodeBudget,
    role: DecodeRole,
    req_id: u64,
) -> Result<DecodedImage, String> {
    decode_image_file_with_budget_report_prof(path, budget, role, req_id).map(|(img, _)| img)
}

#[allow(dead_code)]
pub fn decode_image_file_with_budget_report(
    path: &Path,
    budget: &DecodeBudget,
    role: DecodeRole,
) -> Result<(DecodedImage, DecodeMemoryReport), String> {
    decode_image_file_with_budget_report_prof(path, budget, role, 0)
}

pub fn decode_image_file_with_budget_report_prof(
    path: &Path,
    budget: &DecodeBudget,
    role: DecodeRole,
    req_id: u64,
) -> Result<(DecodedImage, DecodeMemoryReport), String> {
    let (file_size, modified_time) = read_file_basic_info(path);
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .to_string();

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "svg" {
        crate::startup_prof::mark_req(req_id, "file_read_start");
        let img = decode_svg_file(path, file_name, file_size, modified_time, budget, role)?;
        crate::startup_prof::mark_req_detail(
            req_id,
            "decode_exif_done",
            format!(
                "SVG {}x{}",
                img.metadata.render_width, img.metadata.render_height
            ),
        );
        let retained = img.byte_size_estimate();
        return Ok((
            img,
            DecodeMemoryReport {
                retained_bytes: retained,
                inflight_reserved_bytes: retained.min(budget.max_single_image_bytes),
                resize_workspace_bytes: 0,
                peak_pixel_bytes: retained,
            },
        ));
    }

    crate::startup_prof::mark_req(req_id, "file_read_start");
    let raw_bytes = fs::read(path).map_err(|e| format!("无法读取文件: {e}"))?;
    crate::startup_prof::mark_req_detail(req_id, "file_read_done", format!("{}B", raw_bytes.len()));
    let exif = read_exif_summary_from_bytes(&raw_bytes);
    let exif_orientation = exif.as_ref().and_then(|e| e.orientation).unwrap_or(1);

    let detected_format = ImageReader::new(Cursor::new(&raw_bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.format())
        .or_else(|| ImageFormat::from_extension(&ext));

    // Handle animated GIF with pre-frame peak & cumulative memory budget
    if detected_format == Some(ImageFormat::Gif) {
        match decode_animated_gif(
            &raw_bytes,
            path,
            file_name.clone(),
            file_size,
            modified_time.clone(),
            exif.clone(),
            budget,
            role,
        ) {
            Ok(decoded) => {
                crate::startup_prof::mark_req_detail(
                    req_id,
                    "decode_exif_done",
                    format!(
                        "GIF {}x{}x{}f",
                        decoded.0.metadata.render_width,
                        decoded.0.metadata.render_height,
                        decoded.0.metadata.frame_count
                    ),
                );
                return Ok(decoded);
            }
            Err(err) => return Err(err),
        }
    }

    // Handle animated WebP with pre-frame peak & cumulative memory budget
    if detected_format == Some(ImageFormat::WebP) {
        match decode_animated_webp(
            &raw_bytes,
            path,
            file_name.clone(),
            file_size,
            modified_time.clone(),
            exif.clone(),
            budget,
            role,
        ) {
            Ok(Some(decoded)) => {
                crate::startup_prof::mark_req_detail(
                    req_id,
                    "decode_exif_done",
                    format!(
                        "WebP {}x{}x{}f",
                        decoded.0.metadata.render_width,
                        decoded.0.metadata.render_height,
                        decoded.0.metadata.frame_count
                    ),
                );
                return Ok(decoded);
            }
            Ok(None) => {}
            Err(err) => return Err(err),
        }
    }

    // Pre-decode header & true bit-depth inspection using strict Limits (zero pixel alloc yet)
    let decode_limits = build_decode_limits(budget);
    let (decoder, resolved_format) = open_limited_decoder(&raw_bytes, &ext, &decode_limits)
        .map_err(|e| format_decode_error(&e, budget))?;

    let (hw, hh) = decoder.dimensions();
    let color_type = decoder.color_type();
    let raw_source_bytes = decoder.total_bytes() as u128;
    let has_alpha = color_type.has_alpha();
    let swaps_axes = matches!(exif_orientation, 5..=8);
    let (orig_w, orig_h) = if swaps_axes { (hh, hw) } else { (hw, hh) };

    let single_limit = match role {
        DecodeRole::Foreground => budget.max_single_image_bytes,
        DecodeRole::Prefetch => budget
            .max_single_image_bytes
            .min(budget.max_prefetch_entry_bytes),
    };

    let (target_w, target_h, was_scaled) =
        compute_target_dimensions(orig_w, orig_h, single_limit, budget.max_texture_edge);
    let output_rgba_bytes = (target_w as u128) * (target_h as u128) * 4;

    if role == DecodeRole::Prefetch
        && (was_scaled
            || raw_source_bytes > budget.max_prefetch_entry_bytes as u128
            || output_rgba_bytes > budget.max_prefetch_entry_bytes as u128)
    {
        return Err(format!(
            "{}跳过超预取预算的大图预取",
            crate::image_engine::PREFETCH_BUDGET_SKIP_PREFIX
        ));
    }

    // Compute exact peak live pixel bytes BEFORE calling DynamicImage::from_decoder:
    // - Bounded downsampler uses 0 extra 2D workspace (only src + final dst).
    // - Rgba8 unscaled uses zero-copy `into_rgba8()`.
    // - Orientation 2/3/4 runs in-place on `RgbaImage`; only 5/6/7/8 allocates a second rotated output.
    let conversion_peak = if was_scaled {
        raw_source_bytes.saturating_add(output_rgba_bytes)
    } else if color_type == ColorType::Rgba8 {
        raw_source_bytes
    } else {
        raw_source_bytes.saturating_add(output_rgba_bytes)
    };
    let orient_peak = if swaps_axes {
        output_rgba_bytes.saturating_mul(2)
    } else {
        output_rgba_bytes
    };
    let predicted_peak_bytes = raw_source_bytes.max(conversion_peak).max(orient_peak);

    if raw_source_bytes > budget.max_decode_peak_bytes as u128
        || predicted_peak_bytes > budget.max_decode_peak_bytes as u128
    {
        return Err(format!(
            "图片解码峰值超出安全内存上限（{} × {} {:?}，源像素 {}，预计峰值 {} > 上限 {}）",
            hw,
            hh,
            color_type,
            format_bytes(raw_source_bytes.min(u64::MAX as u128) as u64),
            format_bytes(predicted_peak_bytes.min(u64::MAX as u128) as u64),
            format_bytes(budget.max_decode_peak_bytes as u64)
        ));
    }

    let format_name = resolved_format
        .or(detected_format)
        .map(format_display_name)
        .unwrap_or_else(|| ext.to_ascii_uppercase());

    // Decode strictly through the already-limited decoder (NEVER fall back to unlimited helpers!)
    let dyn_img =
        DynamicImage::from_decoder(decoder).map_err(|e| format_decode_error(&e, budget))?;
    let mut peak_pixel_bytes = raw_source_bytes.min(usize::MAX as u128) as usize;

    let mut preview_note = None;
    let mut rgba = if was_scaled {
        let reason = if orig_w.max(orig_h) > budget.max_texture_edge {
            format!(
                "超长图已缩放为 {} × {} 预览（原图 {} × {}，GPU 纹理上限 {}px）",
                target_w, target_h, orig_w, orig_h, budget.max_texture_edge
            )
        } else {
            format!(
                "大图已降采样为 {} × {} 预览（原图 {} × {}，单图内存预算 {}）",
                target_w,
                target_h,
                orig_w,
                orig_h,
                format_bytes(budget.max_single_image_bytes as u64)
            )
        };
        preview_note = Some(reason);
        // Downsample BEFORE applying EXIF orientation so we rotate the smaller preview instead
        // of allocating a full-size rotated copy of the original image!
        let (pre_w, pre_h) = if swaps_axes {
            (target_h, target_w)
        } else {
            (target_w, target_h)
        };
        let out = resize_dynamic_to_rgba8_bounded(&dyn_img, pre_w, pre_h);
        peak_pixel_bytes = peak_pixel_bytes.max(
            (raw_source_bytes.min(usize::MAX as u128) as usize).saturating_add(out.as_raw().len()),
        );
        drop(dyn_img);
        out
    } else {
        let is_rgba8 = matches!(dyn_img, DynamicImage::ImageRgba8(_));
        let out = dyn_img.into_rgba8();
        if !is_rgba8 {
            peak_pixel_bytes = peak_pixel_bytes.max(
                (raw_source_bytes.min(usize::MAX as u128) as usize)
                    .saturating_add(out.as_raw().len()),
            );
        } else {
            peak_pixel_bytes = peak_pixel_bytes.max(out.as_raw().len());
        }
        out
    };

    rgba = apply_exif_orientation_rgba(rgba, exif_orientation);
    if swaps_axes {
        peak_pixel_bytes = peak_pixel_bytes.max(rgba.as_raw().len().saturating_mul(2));
    }

    let (render_w, render_h) = rgba.dimensions();
    crate::startup_prof::mark_req_detail(
        req_id,
        "decode_exif_done",
        format!("{format_name} {render_w}x{render_h} orient={exif_orientation}"),
    );
    let retained_bytes = rgba.as_raw().len();
    let inflight_reserved_bytes = (raw_source_bytes
        .max((hw as u128) * (hh as u128) * 4)
        .min(budget.max_single_image_bytes as u128)) as usize;

    let decoded = DecodedImage {
        frames: vec![DecodedFrame { rgba, delay_ms: 0 }],
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name,
            width: orig_w,
            height: orig_h,
            render_width: render_w,
            render_height: render_h,
            frame_count: 1,
            is_animated: false,
            has_alpha,
            modified_time,
            exif,
            preview_note,
        },
    };

    Ok((
        decoded,
        DecodeMemoryReport {
            retained_bytes,
            inflight_reserved_bytes,
            resize_workspace_bytes: 0,
            peak_pixel_bytes,
        },
    ))
}

fn format_decode_error(err: &ImageError, budget: &DecodeBudget) -> String {
    if is_limit_error(err) {
        format!(
            "图片解码内存超出安全上限（{}）：{err}",
            format_bytes(budget.max_decode_peak_bytes as u64)
        )
    } else {
        format!("解码图片失败: {err}")
    }
}

/// Zero-allocation GIF block scanner checking whether the bitstream contains more than `limit`
/// image descriptors, allowing us to stop decoding BEFORE allocating an excess frame.
fn gif_has_more_frames_than(bytes: &[u8], limit: usize) -> bool {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return false;
    }
    let mut pos = 13usize;
    let packed = bytes[10];
    if (packed & 0x80) != 0 {
        let gct_size = 3usize << ((packed & 0x07) + 1);
        pos = pos.saturating_add(gct_size);
    }
    let mut count = 0usize;
    while pos < bytes.len() {
        match bytes[pos] {
            0x2C => {
                // Image Descriptor
                count += 1;
                if count > limit {
                    return true;
                }
                if pos + 10 > bytes.len() {
                    break;
                }
                let lct_packed = bytes[pos + 9];
                pos += 10;
                if (lct_packed & 0x80) != 0 {
                    let lct_size = 3usize << ((lct_packed & 0x07) + 1);
                    pos = pos.saturating_add(lct_size);
                }
                if pos >= bytes.len() {
                    break;
                }
                pos += 1; // LZW minimum code size
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.saturating_add(sub_len);
                }
            }
            0x21 => {
                // Extension Introducer
                if pos + 2 > bytes.len() {
                    break;
                }
                pos += 2;
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.saturating_add(sub_len);
                }
            }
            0x3B => break, // Trailer
            _ => break,
        }
    }
    false
}

/// Zero-allocation WebP RIFF chunk scanner checking whether there are more than `limit` ANMF chunks.
fn webp_has_more_frames_than(bytes: &[u8], limit: usize) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return false;
    }
    let mut pos = 12usize;
    let mut count = 0usize;
    while pos + 8 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if tag == b"ANMF" {
            count += 1;
            if count > limit {
                return true;
            }
        }
        let padded = chunk_len.saturating_add(chunk_len & 1);
        pos = pos.saturating_add(8).saturating_add(padded);
    }
    false
}

/// Zero-workspace (O(1) stack scratch) bounded downsampler from any `DynamicImage` directly
/// into the final `dst_w × dst_h` `RgbaImage`. Avoids `imageops::resize`'s massive
/// `orig_w × dst_h × 16` RGBA32F intermediate buffer!
pub fn resize_dynamic_to_rgba8_bounded(src: &DynamicImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    match src {
        DynamicImage::ImageRgba8(img) => resize_rgba8_bounded(img, dst_w, dst_h),
        DynamicImage::ImageRgb8(img) => resize_rgb8_to_rgba8_bounded(img, dst_w, dst_h),
        _ => resize_generic_to_rgba8_bounded(src, dst_w, dst_h),
    }
}

/// Zero-workspace bounded downsampler operating directly on `RgbaImage`.
pub fn resize_rgba8_bounded(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    if src_w == dst_w && src_h == dst_h {
        return src.clone();
    }
    let src_raw = src.as_raw();
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let dst_raw = dst.as_mut();
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    if scale_x <= 2.0 && scale_y <= 2.0 {
        // Bilinear interpolation directly from src slice into dst slice (0 bytes workspace)
        for dy in 0..dst_h {
            let fy = ((dy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f64);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = (fy - y0 as f64) as f32;
            let wy0 = 1.0 - wy;
            let row0 = (y0 as usize) * (src_w as usize) * 4;
            let row1 = (y1 as usize) * (src_w as usize) * 4;
            let dst_row = (dy as usize) * (dst_w as usize) * 4;

            for dx in 0..dst_w {
                let fx = ((dx as f64 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f64);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = (fx - x0 as f64) as f32;
                let wx0 = 1.0 - wx;

                let i00 = row0 + (x0 as usize) * 4;
                let i10 = row0 + (x1 as usize) * 4;
                let i01 = row1 + (x0 as usize) * 4;
                let i11 = row1 + (x1 as usize) * 4;

                let w00 = wx0 * wy0;
                let w10 = wx * wy0;
                let w01 = wx0 * wy;
                let w11 = wx * wy;

                let out_i = dst_row + (dx as usize) * 4;
                for c in 0..4 {
                    let v = src_raw[i00 + c] as f32 * w00
                        + src_raw[i10 + c] as f32 * w10
                        + src_raw[i01 + c] as f32 * w01
                        + src_raw[i11 + c] as f32 * w11;
                    dst_raw[out_i + c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    } else {
        // Area box averaging directly into dst slice (0 bytes workspace, crisp anti-aliasing)
        for dy in 0..dst_h {
            let sy0 = ((dy as f64 * scale_y).floor() as u32).min(src_h - 1);
            let sy1 = (((dy as f64 + 1.0) * scale_y).ceil() as u32).clamp(sy0 + 1, src_h);
            let dst_row = (dy as usize) * (dst_w as usize) * 4;

            for dx in 0..dst_w {
                let sx0 = ((dx as f64 * scale_x).floor() as u32).min(src_w - 1);
                let sx1 = (((dx as f64 + 1.0) * scale_x).ceil() as u32).clamp(sx0 + 1, src_w);
                let mut acc = [0u64; 4];
                let mut count = 0u64;
                for sy in sy0..sy1 {
                    let row = (sy as usize) * (src_w as usize) * 4;
                    for sx in sx0..sx1 {
                        let i = row + (sx as usize) * 4;
                        acc[0] += src_raw[i] as u64;
                        acc[1] += src_raw[i + 1] as u64;
                        acc[2] += src_raw[i + 2] as u64;
                        acc[3] += src_raw[i + 3] as u64;
                        count += 1;
                    }
                }
                let out_i = dst_row + (dx as usize) * 4;
                let half = count / 2;
                for c in 0..4 {
                    dst_raw[out_i + c] = ((acc[c] + half) / count) as u8;
                }
            }
        }
    }
    dst
}

fn resize_rgb8_to_rgba8_bounded(src: &image::RgbImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    let src_raw = src.as_raw();
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let dst_raw = dst.as_mut();
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    if scale_x <= 2.0 && scale_y <= 2.0 {
        for dy in 0..dst_h {
            let fy = ((dy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f64);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = (fy - y0 as f64) as f32;
            let wy0 = 1.0 - wy;
            let row0 = (y0 as usize) * (src_w as usize) * 3;
            let row1 = (y1 as usize) * (src_w as usize) * 3;
            let dst_row = (dy as usize) * (dst_w as usize) * 4;

            for dx in 0..dst_w {
                let fx = ((dx as f64 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f64);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = (fx - x0 as f64) as f32;
                let wx0 = 1.0 - wx;

                let i00 = row0 + (x0 as usize) * 3;
                let i10 = row0 + (x1 as usize) * 3;
                let i01 = row1 + (x0 as usize) * 3;
                let i11 = row1 + (x1 as usize) * 3;

                let w00 = wx0 * wy0;
                let w10 = wx * wy0;
                let w01 = wx0 * wy;
                let w11 = wx * wy;

                let out_i = dst_row + (dx as usize) * 4;
                for c in 0..3 {
                    let v = src_raw[i00 + c] as f32 * w00
                        + src_raw[i10 + c] as f32 * w10
                        + src_raw[i01 + c] as f32 * w01
                        + src_raw[i11 + c] as f32 * w11;
                    dst_raw[out_i + c] = v.round().clamp(0.0, 255.0) as u8;
                }
                dst_raw[out_i + 3] = 255;
            }
        }
    } else {
        for dy in 0..dst_h {
            let sy0 = ((dy as f64 * scale_y).floor() as u32).min(src_h - 1);
            let sy1 = (((dy as f64 + 1.0) * scale_y).ceil() as u32).clamp(sy0 + 1, src_h);
            let dst_row = (dy as usize) * (dst_w as usize) * 4;

            for dx in 0..dst_w {
                let sx0 = ((dx as f64 * scale_x).floor() as u32).min(src_w - 1);
                let sx1 = (((dx as f64 + 1.0) * scale_x).ceil() as u32).clamp(sx0 + 1, src_w);
                let mut acc = [0u64; 3];
                let mut count = 0u64;
                for sy in sy0..sy1 {
                    let row = (sy as usize) * (src_w as usize) * 3;
                    for sx in sx0..sx1 {
                        let i = row + (sx as usize) * 3;
                        acc[0] += src_raw[i] as u64;
                        acc[1] += src_raw[i + 1] as u64;
                        acc[2] += src_raw[i + 2] as u64;
                        count += 1;
                    }
                }
                let out_i = dst_row + (dx as usize) * 4;
                let half = count / 2;
                for c in 0..3 {
                    dst_raw[out_i + c] = ((acc[c] + half) / count) as u8;
                }
                dst_raw[out_i + 3] = 255;
            }
        }
    }
    dst
}

fn resize_generic_to_rgba8_bounded(src: &DynamicImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    if scale_x <= 2.0 && scale_y <= 2.0 {
        for dy in 0..dst_h {
            let fy = ((dy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f64);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = (fy - y0 as f64) as f32;
            let wy0 = 1.0 - wy;
            for dx in 0..dst_w {
                let fx = ((dx as f64 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f64);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = (fx - x0 as f64) as f32;
                let wx0 = 1.0 - wx;
                let p00 = src.get_pixel(x0, y0).0;
                let p10 = src.get_pixel(x1, y0).0;
                let p01 = src.get_pixel(x0, y1).0;
                let p11 = src.get_pixel(x1, y1).0;
                let w00 = wx0 * wy0;
                let w10 = wx * wy0;
                let w01 = wx0 * wy;
                let w11 = wx * wy;
                let mut out = [0u8; 4];
                for c in 0..4 {
                    let v = p00[c] as f32 * w00
                        + p10[c] as f32 * w10
                        + p01[c] as f32 * w01
                        + p11[c] as f32 * w11;
                    out[c] = v.round().clamp(0.0, 255.0) as u8;
                }
                dst.put_pixel(dx, dy, Rgba(out));
            }
        }
    } else {
        for dy in 0..dst_h {
            let sy0 = ((dy as f64 * scale_y).floor() as u32).min(src_h - 1);
            let sy1 = (((dy as f64 + 1.0) * scale_y).ceil() as u32).clamp(sy0 + 1, src_h);
            for dx in 0..dst_w {
                let sx0 = ((dx as f64 * scale_x).floor() as u32).min(src_w - 1);
                let sx1 = (((dx as f64 + 1.0) * scale_x).ceil() as u32).clamp(sx0 + 1, src_w);
                let mut acc = [0u64; 4];
                let mut count = 0u64;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let p = src.get_pixel(sx, sy).0;
                        acc[0] += p[0] as u64;
                        acc[1] += p[1] as u64;
                        acc[2] += p[2] as u64;
                        acc[3] += p[3] as u64;
                        count += 1;
                    }
                }
                let half = count / 2;
                dst.put_pixel(
                    dx,
                    dy,
                    Rgba([
                        ((acc[0] + half) / count) as u8,
                        ((acc[1] + half) / count) as u8,
                        ((acc[2] + half) / count) as u8,
                        ((acc[3] + half) / count) as u8,
                    ]),
                );
            }
        }
    }
    dst
}

#[allow(clippy::too_many_arguments)]
fn decode_animated_gif(
    raw_bytes: &[u8],
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
    exif: Option<crate::model::ExifSummary>,
    budget: &DecodeBudget,
    role: DecodeRole,
) -> Result<(DecodedImage, DecodeMemoryReport), String> {
    let mut decoder = GifDecoder::new(Cursor::new(raw_bytes)).map_err(|e| e.to_string())?;
    decoder
        .set_limits(build_decode_limits(budget))
        .map_err(|e| format_decode_error(&e, budget))?;
    let (orig_w, orig_h) = decoder.dimensions();
    let frame_raw_bytes = (orig_w as u128) * (orig_h as u128) * 4;

    let limit_bytes = match role {
        DecodeRole::Foreground => budget.max_single_image_bytes,
        DecodeRole::Prefetch => budget
            .max_single_image_bytes
            .min(budget.max_prefetch_entry_bytes),
    };
    if role == DecodeRole::Prefetch && frame_raw_bytes > limit_bytes as u128 {
        return Err(format!(
            "{}GIF 单帧超预取预算，跳过预取",
            crate::image_engine::PREFETCH_BUDGET_SKIP_PREFIX
        ));
    }

    let (target_w, target_h, need_scale) =
        compute_target_dimensions(orig_w, orig_h, limit_bytes, budget.max_texture_edge);
    let target_frame_bytes = (target_w as u128) * (target_h as u128) * 4;

    // Account for decoder internal composite canvas + yielded frame (+ scaled output if resizing).
    let per_step_scratch = frame_raw_bytes
        .saturating_mul(2)
        .saturating_add(if need_scale { target_frame_bytes } else { 0 });
    if per_step_scratch > budget.max_decode_peak_bytes as u128 {
        return Err(format!(
            "GIF 帧尺寸过大（{orig_w} × {orig_h}，单帧合成峰值 {}），超出安全内存上限 {}",
            format_bytes(per_step_scratch.min(u64::MAX as u128) as u64),
            format_bytes(budget.max_decode_peak_bytes as u64)
        ));
    }

    let mut frames_iter = decoder.into_frames();
    let mut frames = Vec::new();
    let mut accumulated_bytes: usize = 0;
    let mut peak_pixel_bytes: usize = 0;
    let mut truncated = false;

    loop {
        // Pre-check BEFORE decoding the next frame so we NEVER allocate an excess frame!
        if !frames.is_empty() {
            let next_retained = (accumulated_bytes as u128).saturating_add(target_frame_bytes);
            let next_peak = (accumulated_bytes as u128).saturating_add(per_step_scratch);
            if next_retained > limit_bytes as u128
                || next_peak > budget.max_decode_peak_bytes as u128
            {
                if gif_has_more_frames_than(raw_bytes, frames.len()) {
                    if role == DecodeRole::Prefetch {
                        return Err(format!(
                            "{}长动图超出预取预算，跳过后台预取",
                            crate::image_engine::PREFETCH_BUDGET_SKIP_PREFIX
                        ));
                    }
                    truncated = true;
                }
                break;
            }
        }

        let Some(frame_res) = frames_iter.next() else {
            break;
        };
        let frame = frame_res.map_err(|e| format_decode_error(&e, budget))?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = if den == 0 {
            100
        } else {
            let ms = (num as f32 / den as f32).round() as u32;
            if ms < 16 { 100 } else { ms }
        };

        let mut buf = frame.into_buffer();
        let step_peak = (accumulated_bytes as u128)
            .saturating_add(per_step_scratch)
            .min(usize::MAX as u128) as usize;
        peak_pixel_bytes = peak_pixel_bytes.max(step_peak);

        if need_scale && buf.dimensions() != (target_w, target_h) {
            buf = resize_rgba8_bounded(&buf, target_w, target_h);
        }
        let this_bytes = buf.as_raw().len();
        accumulated_bytes = accumulated_bytes.saturating_add(this_bytes);
        frames.push(DecodedFrame {
            rgba: buf,
            delay_ms,
        });
    }

    if frames.is_empty() {
        return Err("GIF 未包含有效帧".to_string());
    }
    let (render_w, render_h) = frames[0].rgba.dimensions();
    let frame_count = frames.len();
    let is_animated = frame_count > 1;
    let preview_note = if truncated {
        Some(if frame_count == 1 {
            format!(
                "动图超出单图预算（{}），已降级为首帧预览",
                format_bytes(budget.max_single_image_bytes as u64)
            )
        } else {
            format!(
                "动图超出单图预算（{}），已安全限制加载前 {} 帧",
                format_bytes(budget.max_single_image_bytes as u64),
                frame_count
            )
        })
    } else if need_scale {
        Some(format!(
            "大尺寸 GIF 已缩放为 {} × {} 预览（原图 {} × {}）",
            render_w, render_h, orig_w, orig_h
        ))
    } else {
        None
    };

    let decoded = DecodedImage {
        frames,
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name: if is_animated {
                "GIF (动图)".to_string()
            } else if truncated {
                "GIF (首帧预览)".to_string()
            } else {
                "GIF".to_string()
            },
            width: orig_w,
            height: orig_h,
            render_width: render_w,
            render_height: render_h,
            frame_count,
            is_animated,
            has_alpha: true,
            modified_time,
            exif,
            preview_note,
        },
    };
    let report = DecodeMemoryReport {
        retained_bytes: accumulated_bytes,
        inflight_reserved_bytes: (frame_raw_bytes.min(budget.max_single_image_bytes as u128))
            as usize,
        resize_workspace_bytes: 0,
        peak_pixel_bytes: peak_pixel_bytes.max(accumulated_bytes),
    };
    Ok((decoded, report))
}

#[allow(clippy::too_many_arguments)]
fn decode_animated_webp(
    raw_bytes: &[u8],
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
    exif: Option<crate::model::ExifSummary>,
    budget: &DecodeBudget,
    role: DecodeRole,
) -> Result<Option<(DecodedImage, DecodeMemoryReport)>, String> {
    let mut decoder = WebPDecoder::new(Cursor::new(raw_bytes)).map_err(|e| e.to_string())?;
    decoder
        .set_limits(build_decode_limits(budget))
        .map_err(|e| format_decode_error(&e, budget))?;
    if !decoder.has_animation() {
        return Ok(None);
    }
    let (orig_w, orig_h) = decoder.dimensions();
    let frame_raw_bytes = (orig_w as u128) * (orig_h as u128) * 4;

    let limit_bytes = match role {
        DecodeRole::Foreground => budget.max_single_image_bytes,
        DecodeRole::Prefetch => budget
            .max_single_image_bytes
            .min(budget.max_prefetch_entry_bytes),
    };
    if role == DecodeRole::Prefetch && frame_raw_bytes > limit_bytes as u128 {
        return Err(format!(
            "{}WebP 动图单帧超预取预算，跳过预取",
            crate::image_engine::PREFETCH_BUDGET_SKIP_PREFIX
        ));
    }

    let (target_w, target_h, need_scale) =
        compute_target_dimensions(orig_w, orig_h, limit_bytes, budget.max_texture_edge);
    let target_frame_bytes = (target_w as u128) * (target_h as u128) * 4;
    let per_step_scratch = frame_raw_bytes
        .saturating_mul(2)
        .saturating_add(if need_scale { target_frame_bytes } else { 0 });
    if per_step_scratch > budget.max_decode_peak_bytes as u128 {
        return Err(format!(
            "WebP 动图帧尺寸过大（{orig_w} × {orig_h}，单帧合成峰值 {}），超出安全内存上限 {}",
            format_bytes(per_step_scratch.min(u64::MAX as u128) as u64),
            format_bytes(budget.max_decode_peak_bytes as u64)
        ));
    }

    let mut frames_iter = decoder.into_frames();
    let mut frames = Vec::new();
    let mut accumulated_bytes: usize = 0;
    let mut peak_pixel_bytes: usize = 0;
    let mut truncated = false;

    loop {
        if !frames.is_empty() {
            let next_retained = (accumulated_bytes as u128).saturating_add(target_frame_bytes);
            let next_peak = (accumulated_bytes as u128).saturating_add(per_step_scratch);
            if next_retained > limit_bytes as u128
                || next_peak > budget.max_decode_peak_bytes as u128
            {
                if webp_has_more_frames_than(raw_bytes, frames.len()) {
                    if role == DecodeRole::Prefetch {
                        return Err(format!(
                            "{}长 WebP 动图超出预取预算，跳过后台预取",
                            crate::image_engine::PREFETCH_BUDGET_SKIP_PREFIX
                        ));
                    }
                    truncated = true;
                }
                break;
            }
        }

        let Some(frame_res) = frames_iter.next() else {
            break;
        };
        let frame = frame_res.map_err(|e| format_decode_error(&e, budget))?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = if den == 0 {
            80
        } else {
            let ms = (num as f32 / den as f32).round() as u32;
            if ms < 16 { 80 } else { ms }
        };

        let mut buf = frame.into_buffer();
        let step_peak = (accumulated_bytes as u128)
            .saturating_add(per_step_scratch)
            .min(usize::MAX as u128) as usize;
        peak_pixel_bytes = peak_pixel_bytes.max(step_peak);

        if need_scale && buf.dimensions() != (target_w, target_h) {
            buf = resize_rgba8_bounded(&buf, target_w, target_h);
        }
        let this_bytes = buf.as_raw().len();
        accumulated_bytes = accumulated_bytes.saturating_add(this_bytes);
        frames.push(DecodedFrame {
            rgba: buf,
            delay_ms,
        });
    }

    if frames.is_empty() {
        return Ok(None);
    }
    if frames.len() == 1 && !truncated {
        return Ok(None);
    }

    let (render_w, render_h) = frames[0].rgba.dimensions();
    let frame_count = frames.len();
    let is_animated = frame_count > 1;
    let preview_note = if truncated {
        Some(if frame_count == 1 {
            format!(
                "WebP 动图超出单图预算（{}），已降级为首帧预览",
                format_bytes(budget.max_single_image_bytes as u64)
            )
        } else {
            format!(
                "WebP 动图超出单图预算（{}），已安全限制加载前 {} 帧",
                format_bytes(budget.max_single_image_bytes as u64),
                frame_count
            )
        })
    } else if need_scale {
        Some(format!(
            "大尺寸 WebP 动图已缩放为 {} × {} 预览（原图 {} × {}）",
            render_w, render_h, orig_w, orig_h
        ))
    } else {
        None
    };

    let decoded = DecodedImage {
        frames,
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name: if is_animated {
                "WebP (动图)".to_string()
            } else {
                "WebP (首帧预览)".to_string()
            },
            width: orig_w,
            height: orig_h,
            render_width: render_w,
            render_height: render_h,
            frame_count,
            is_animated,
            has_alpha: true,
            modified_time,
            exif,
            preview_note,
        },
    };
    let report = DecodeMemoryReport {
        retained_bytes: accumulated_bytes,
        inflight_reserved_bytes: (frame_raw_bytes.min(budget.max_single_image_bytes as u128))
            as usize,
        resize_workspace_bytes: 0,
        peak_pixel_bytes: peak_pixel_bytes.max(accumulated_bytes),
    };
    Ok(Some((decoded, report)))
}

fn decode_svg_file(
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
    budget: &DecodeBudget,
    role: DecodeRole,
) -> Result<DecodedImage, String> {
    let svg_data = fs::read(path).map_err(|e| format!("无法读取 SVG: {e}"))?;
    let mut opts = usvg::Options::default();
    opts.resources_dir = path.parent().map(Path::to_path_buf);
    let tree =
        usvg::Tree::from_data(&svg_data, &opts).map_err(|e| format!("解析 SVG 失败: {e}"))?;

    let svg_size = tree.size();
    let src_w = svg_size.width().max(1.0);
    let src_h = svg_size.height().max(1.0);

    let max_dim = src_w.max(src_h);
    let scale = if max_dim < 1600.0 {
        (1600.0 / max_dim).min(8.0)
    } else if max_dim > 4096.0 {
        4096.0 / max_dim
    } else {
        1.0
    };

    let ideal_w = ((src_w * scale).round() as u32).clamp(1, 4096);
    let ideal_h = ((src_h * scale).round() as u32).clamp(1, 4096);

    let limit_bytes = match role {
        DecodeRole::Foreground => budget.max_single_image_bytes,
        DecodeRole::Prefetch => budget
            .max_single_image_bytes
            .min(budget.max_prefetch_entry_bytes),
    };
    let (target_w, target_h, _) =
        compute_target_dimensions(ideal_w, ideal_h, limit_bytes, budget.max_texture_edge);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(target_w, target_h)
        .ok_or_else(|| "创建 SVG 渲染缓冲失败".to_string())?;
    let transform =
        resvg::tiny_skia::Transform::from_scale(target_w as f32 / src_w, target_h as f32 / src_h);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // Convert premultiplied RGBA (tiny-skia) -> straight RGBA
    let mut rgba_bytes = pixmap.take();
    for px in rgba_bytes.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = a as f32 / 255.0;
            px[0] = ((px[0] as f32 / af).min(255.0)) as u8;
            px[1] = ((px[1] as f32 / af).min(255.0)) as u8;
            px[2] = ((px[2] as f32 / af).min(255.0)) as u8;
        }
    }

    let rgba = RgbaImage::from_raw(target_w, target_h, rgba_bytes)
        .ok_or_else(|| "构造 SVG RGBA 图像失败".to_string())?;

    Ok(DecodedImage {
        frames: vec![DecodedFrame { rgba, delay_ms: 0 }],
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name: "SVG (矢量)".to_string(),
            width: target_w,
            height: target_h,
            render_width: target_w,
            render_height: target_h,
            frame_count: 1,
            is_animated: false,
            has_alpha: true,
            modified_time,
            exif: None,
            preview_note: None,
        },
    })
}

fn apply_exif_orientation_rgba(mut img: RgbaImage, orientation: u32) -> RgbaImage {
    match orientation {
        2 => {
            imageops::flip_horizontal_in_place(&mut img);
            img
        }
        3 => {
            imageops::rotate180_in_place(&mut img);
            img
        }
        4 => {
            imageops::flip_vertical_in_place(&mut img);
            img
        }
        5 => {
            let mut r = imageops::rotate90(&img);
            imageops::flip_horizontal_in_place(&mut r);
            r
        }
        6 => imageops::rotate90(&img),
        7 => {
            let mut r = imageops::rotate270(&img);
            imageops::flip_horizontal_in_place(&mut r);
            r
        }
        8 => imageops::rotate270(&img),
        _ => img,
    }
}

pub fn apply_transform(img: &RgbaImage, transform: TransformState) -> RgbaImage {
    if transform.is_identity() {
        return img.clone();
    }
    let mut out = match transform.rotation {
        Rotation::Deg0 => img.clone(),
        Rotation::Deg90 => imageops::rotate90(img),
        Rotation::Deg180 => imageops::rotate180(img),
        Rotation::Deg270 => imageops::rotate270(img),
    };
    if transform.flip_h {
        imageops::flip_horizontal_in_place(&mut out);
    }
    if transform.flip_v {
        imageops::flip_vertical_in_place(&mut out);
    }
    out
}

/// Swaps R and B channels in-place (RGBA <-> BGRA) with zero extra pixel buffer allocation.
#[allow(dead_code)]
pub fn swap_rb_in_place(img: &mut RgbaImage) {
    for px in img.as_mut().chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// Converts BGRA bytes back into straight RGBA bytes on demand.
#[allow(dead_code)]
pub fn bgra_bytes_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = bgra.to_vec();
    for px in out.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    out
}

/// Converts straight RGBA pixel bytes into BGRA ordering (kept for direct callers & tests).
#[allow(dead_code)]
pub fn rgba_to_bgra(rgba: &RgbaImage) -> RgbaImage {
    let mut bgra = rgba.clone();
    swap_rb_in_place(&mut bgra);
    bgra
}

fn format_display_name(fmt: ImageFormat) -> String {
    match fmt {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::WebP => "WebP",
        ImageFormat::Pnm => "PNM",
        ImageFormat::Tiff => "TIFF",
        ImageFormat::Tga => "TGA",
        ImageFormat::Dds => "DDS",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Ico => "ICO",
        ImageFormat::Hdr => "HDR",
        ImageFormat::OpenExr => "OpenEXR",
        ImageFormat::Farbfeld => "Farbfeld",
        ImageFormat::Avif => "AVIF",
        ImageFormat::Qoi => "QOI",
        _ => "Image",
    }
    .to_string()
}

#[allow(dead_code)]
pub fn file_readable(path: &Path) -> bool {
    File::open(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba};

    #[test]
    fn test_apply_transform_rotate90_and_flip() {
        let mut img = RgbaImage::new(2, 1);
        img.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, Rgba([0, 255, 0, 255]));

        let t = TransformState {
            rotation: Rotation::Deg90,
            flip_h: false,
            flip_v: false,
        };
        let rotated = apply_transform(&img, t);
        assert_eq!(rotated.dimensions(), (1, 2));
        assert_eq!(*rotated.get_pixel(0, 0), Rgba([255, 0, 0, 255]));
        assert_eq!(*rotated.get_pixel(0, 1), Rgba([0, 255, 0, 255]));
    }

    #[test]
    fn test_rgba_to_bgra_swaps_rb() {
        let mut img = RgbaImage::new(1, 1);
        img.put_pixel(0, 0, Rgba([10, 20, 30, 255]));
        let bgra = rgba_to_bgra(&img);
        assert_eq!(*bgra.get_pixel(0, 0), Rgba([30, 20, 10, 255]));
    }

    #[test]
    fn test_decode_svg_asset_end_to_end() {
        let svg_path = Path::new("assets/app-icon.svg");
        let decoded = decode_image_file(svg_path).expect("app-icon.svg should decode cleanly");
        assert_eq!(decoded.metadata.format_name, "SVG (矢量)");
        assert!(decoded.metadata.width >= 1000);
        assert!(decoded.metadata.height >= 1000);
        assert!(decoded.metadata.has_alpha);
        assert_eq!(decoded.frames.len(), 1);
    }

    #[test]
    fn test_decode_png_roundtrip() {
        let tmp_path = std::env::temp_dir().join("lumina_test_roundtrip.png");
        let mut img = RgbaImage::new(32, 24);
        img.put_pixel(5, 5, Rgba([12, 180, 240, 200]));
        img.save(&tmp_path).expect("save test png");

        let decoded = decode_image_file(&tmp_path).expect("decode test png");
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(decoded.metadata.width, 32);
        assert_eq!(decoded.metadata.height, 24);
        assert_eq!(decoded.metadata.format_name, "PNG");
        assert!(decoded.metadata.has_alpha);
        assert_eq!(
            *decoded.frames[0].rgba.get_pixel(5, 5),
            Rgba([12, 180, 240, 200])
        );
    }

    #[test]
    fn test_p1_01_static_image_over_single_budget_downsamples_and_preserves_orig_dims() {
        let tmp_path = std::env::temp_dir().join("lumina_p1_01_large_static.png");
        // 200 x 100 = 80,000 bytes uncompressed RGBA
        let img = RgbaImage::from_pixel(200, 100, Rgba([50, 100, 150, 255]));
        img.save(&tmp_path).expect("save png");

        // Tight single-image budget of 16,000 bytes (1/5 of raw), decode peak ceiling 256 KiB
        let budget = DecodeBudget {
            max_single_image_bytes: 16_000,
            max_decode_peak_bytes: 256 * 1024,
            max_prefetch_entry_bytes: 8_000,
            ..DecodeBudget::default()
        };

        // Foreground downsamples gracefully into <= 16,000 bytes while preserving original 200x100
        let fg = decode_image_file_with_budget(&tmp_path, &budget, DecodeRole::Foreground)
            .expect("foreground downsample should succeed");
        assert_eq!(fg.metadata.width, 200);
        assert_eq!(fg.metadata.height, 100);
        assert!(fg.byte_size_estimate() <= 16_000);
        assert!(fg.metadata.render_width < 200);
        assert!(fg.metadata.preview_note.is_some());

        // Prefetch skips oversized image without wasting memory
        let pf = decode_image_file_with_budget(&tmp_path, &budget, DecodeRole::Prefetch);
        assert!(pf.is_err());

        // Hard decode peak ceiling rejects BEFORE decoding pixels
        let tiny_peak_budget = DecodeBudget {
            max_decode_peak_bytes: 10_000,
            ..budget
        };
        let rejected =
            decode_image_file_with_budget(&tmp_path, &tiny_peak_budget, DecodeRole::Foreground);
        assert!(rejected.is_err());

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_p1_01_animated_gif_cumulative_frame_budget_caps_memory() {
        let tmp_path = std::env::temp_dir().join("lumina_p1_01_anim.gif");
        {
            let file = File::create(&tmp_path).expect("create gif");
            let mut enc = GifEncoder::new(file);
            // 10 frames of 40x40 => each RGBA frame is 6,400 bytes, total 64,000 bytes
            for i in 0..10u8 {
                let buf = RgbaImage::from_pixel(40, 40, Rgba([i * 20, 80, 160, 255]));
                let frame = Frame::from_parts(buf, 0, 0, Delay::from_numer_denom_ms(50, 1));
                enc.encode_frame(frame).expect("encode gif frame");
            }
        }

        // Single-image budget = 20,000 bytes => fits at most 3 frames (3 * 6,400 = 19,200 <= 20,000)
        let budget = DecodeBudget {
            max_single_image_bytes: 20_000,
            max_decode_peak_bytes: 256 * 1024,
            max_prefetch_entry_bytes: 12_000,
            ..DecodeBudget::default()
        };

        let fg = decode_image_file_with_budget(&tmp_path, &budget, DecodeRole::Foreground)
            .expect("capped animation should decode");
        assert_eq!(fg.frames.len(), 3);
        assert!(fg.byte_size_estimate() <= 20_000);
        assert!(fg.metadata.preview_note.is_some());

        // Prefetch skips long animation that exceeds prefetch budget
        let pf = decode_image_file_with_budget(&tmp_path, &budget, DecodeRole::Prefetch);
        assert!(pf.is_err());

        // Budget smaller than 2 frames (8,000 bytes) => falls back cleanly to first-frame preview
        let first_frame_budget = DecodeBudget {
            max_single_image_bytes: 8_000,
            ..budget
        };
        let first_only =
            decode_image_file_with_budget(&tmp_path, &first_frame_budget, DecodeRole::Foreground)
                .expect("first-frame fallback should succeed");
        assert_eq!(first_only.frames.len(), 1);
        assert!(!first_only.metadata.is_animated);
        assert!(first_only.byte_size_estimate() <= 8_000);

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_p1_03_atlas_edge_16384_and_16385_both_orientations() {
        let budget = DecodeBudget::default();
        assert_eq!(budget.max_texture_edge, 16384);

        let cases = [
            ("lumina_p1_03_h16384.png", 16384u32, 32u32, false),
            ("lumina_p1_03_h16385.png", 16385u32, 32u32, true),
            ("lumina_p1_03_v16384.png", 32u32, 16384u32, false),
            ("lumina_p1_03_v16385.png", 32u32, 16385u32, true),
        ];

        for (file_name, w, h, expect_scaled) in cases {
            let tmp = std::env::temp_dir().join(file_name);
            let img = RgbaImage::from_pixel(w, h, Rgba([100, 150, 200, 255]));
            img.save(&tmp).expect("save narrow long png");

            let loaded = crate::image_engine::LoadedImage::load_from_path_with_budget(
                &tmp,
                &budget,
                DecodeRole::Foreground,
            )
            .expect("long narrow image must load into preview cleanly");
            let _ = std::fs::remove_file(&tmp);

            // Original dimensions are always preserved in metadata
            assert_eq!(loaded.metadata.width, w);
            assert_eq!(loaded.metadata.height, h);

            // Uploaded RenderFrames dimensions MUST strictly stay <= 16384 on BOTH axes
            let (rw, rh) = loaded.base_render.size(0);
            assert!(rw > 0 && rw <= 16384);
            assert!(rh > 0 && rh <= 16384);
            assert_eq!(loaded.metadata.render_width, rw);
            assert_eq!(loaded.metadata.render_height, rh);

            if expect_scaled {
                assert!(loaded.metadata.preview_note.is_some());
                assert_eq!(
                    loaded
                        .metadata
                        .render_width
                        .max(loaded.metadata.render_height),
                    16384
                );
            } else {
                assert!(loaded.metadata.preview_note.is_none());
                assert_eq!(loaded.metadata.render_width, w);
                assert_eq!(loaded.metadata.render_height, h);
            }
        }
    }

    #[test]
    fn test_r2_06_limits_high_bit_depth_bounded_resize_anim_truncation_and_format_fallback() {
        use image::{ImageBuffer, Rgba};

        // 1. High bit-depth: 512x512 16-bit RGBA PNG = 2 MiB raw source pixels -> MUST fail BEFORE
        //    allocating oversized pixels under a 1 MiB decode peak limit (even via LoadedImage!).
        let tmp16 = std::env::temp_dir().join("lumina_r2_06_512_rgba16.png");
        let img16: ImageBuffer<Rgba<u16>, Vec<u16>> =
            ImageBuffer::from_pixel(512, 512, Rgba([65535u16, 12345, 54321, 65535]));
        img16.save(&tmp16).expect("save 16-bit png");

        // Header estimate MUST reflect true 16-bit source bytes (2 MiB, not 1 MiB)!
        assert_eq!(estimate_decoded_frame_bytes(&tmp16), 512 * 512 * 8);

        let tight_1mib = DecodeBudget {
            max_single_image_bytes: 1024 * 1024,
            max_decode_peak_bytes: 1024 * 1024,
            ..DecodeBudget::default()
        };
        let (err_16, peak_16bit_fail) = crate::alloc_probe::measure_thread_heap_peak(|| {
            crate::image_engine::LoadedImage::load_from_path_with_budget(
                &tmp16,
                &tight_1mib,
                DecodeRole::Foreground,
            )
        });
        assert!(
            err_16.is_err(),
            "512x512 RGBA16 (2 MiB) must fail under 1 MiB decode peak budget"
        );
        // Proves on the REAL system heap allocator that the 2 MiB pixel buffer was NEVER allocated!
        assert!(
            peak_16bit_fail < 512 * 1024,
            "16-bit PNG rejected pre-decode must not allocate pixel buffer (measured heap peak = {peak_16bit_fail} B)"
        );

        // 2. Format fallback MUST preserve the EXACT same Limits:
        //    (a) 16-bit 2 MiB PNG disguised with `.jpg` extension STILL fails under 1 MiB limit!
        let tmp16_as_jpg = std::env::temp_dir().join("lumina_r2_06_disguised_16bit.jpg");
        std::fs::copy(&tmp16, &tmp16_as_jpg).expect("copy 16-bit png as jpg");
        let (disguised_err, peak_disguised_fail) =
            crate::alloc_probe::measure_thread_heap_peak(|| {
                decode_image_file_with_budget(&tmp16_as_jpg, &tight_1mib, DecodeRole::Foreground)
            });
        assert!(
            disguised_err.is_err(),
            "format mismatch extension must NEVER bypass 1 MiB decode limit"
        );
        assert!(peak_disguised_fail < 512 * 1024);
        let _ = std::fs::remove_file(&tmp16);
        let _ = std::fs::remove_file(&tmp16_as_jpg);

        //    (b) Small valid 8-bit PNG disguised with `.jpg` extension decodes cleanly under tight limits!
        let tmp8_as_jpg = std::env::temp_dir().join("lumina_r2_06_small_png_as.jpg");
        {
            let small = RgbaImage::from_pixel(32, 24, Rgba([10, 200, 30, 255]));
            let mut file = File::create(&tmp8_as_jpg).unwrap();
            small
                .write_to(&mut file, ImageFormat::Png)
                .expect("write png bytes to .jpg");
        }
        let ((fb_img, fb_rep), fb_heap_peak) = crate::alloc_probe::measure_thread_heap_peak(|| {
            decode_image_file_with_budget_report(
                &tmp8_as_jpg,
                &DecodeBudget {
                    max_single_image_bytes: 64 * 1024,
                    max_decode_peak_bytes: 128 * 1024,
                    ..DecodeBudget::default()
                },
                DecodeRole::Foreground,
            )
            .expect("valid misnamed PNG should decode cleanly within budget")
        });
        let _ = std::fs::remove_file(&tmp8_as_jpg);
        assert_eq!(fb_img.metadata.width, 32);
        assert_eq!(fb_img.metadata.height, 24);
        assert_eq!(fb_rep.retained_bytes, 32 * 24 * 4);
        assert_eq!(fb_rep.resize_workspace_bytes, 0);

        // 3. Narrow/long resize with bounded 0-workspace downsampler:
        //    2049 x 64 RGBA8 = 524,544 bytes (~512 KiB). With max_texture_edge = 1024, target = 1024 x 32 = 131,072 bytes.
        //    Old `imageops::resize` would have allocated 2049*32*16 = 1,049,088 B RGBA32F workspace alone (heap peak > 1.7 MiB)!
        //    Our bounded resizer allocates 0 workspace bytes, keeping REAL measured heap peak well below 1 MiB!
        let tmp_narrow = std::env::temp_dir().join("lumina_r2_06_narrow_2049x64.png");
        let narrow = RgbaImage::from_pixel(2049, 64, Rgba([40, 120, 200, 255]));
        narrow.save(&tmp_narrow).expect("save narrow png");

        let narrow_budget = DecodeBudget {
            max_single_image_bytes: 256 * 1024,
            max_decode_peak_bytes: 768 * 1024,
            max_texture_edge: 1024,
            ..DecodeBudget::default()
        };
        let ((n_img, n_rep), narrow_heap_peak) =
            crate::alloc_probe::measure_thread_heap_peak(|| {
                decode_image_file_with_budget_report(
                    &tmp_narrow,
                    &narrow_budget,
                    DecodeRole::Foreground,
                )
                .expect("narrow resize must fit in 768 KiB with 0-workspace resizer")
            });
        let _ = std::fs::remove_file(&tmp_narrow);
        assert_eq!(n_img.metadata.width, 2049);
        assert_eq!(n_img.metadata.height, 64);
        assert_eq!(n_img.metadata.render_width, 1024);
        assert_eq!(n_img.metadata.render_height, 32);
        assert_eq!(n_rep.resize_workspace_bytes, 0);
        assert_eq!(n_rep.retained_bytes, 1024 * 32 * 4);
        assert!(n_rep.peak_pixel_bytes <= narrow_budget.max_decode_peak_bytes);
        assert!(
            narrow_heap_peak < 1024 * 1024,
            "0-workspace narrow resize real heap peak must stay < 1 MiB (got {narrow_heap_peak} B)"
        );
        assert_eq!(
            *n_img.frames[0].rgba.get_pixel(500, 16),
            Rgba([40, 120, 200, 255])
        );

        // 4. Multi-frame GIF peak-aware truncation BEFORE allocating excess next frame:
        let tmp_gif = std::env::temp_dir().join("lumina_r2_06_peak_trunc.gif");
        {
            let file = File::create(&tmp_gif).unwrap();
            let mut enc = GifEncoder::new(file);
            for i in 0..10u8 {
                let buf = RgbaImage::from_pixel(40, 40, Rgba([i * 20, 90, 150, 255]));
                enc.encode_frame(Frame::from_parts(
                    buf,
                    0,
                    0,
                    Delay::from_numer_denom_ms(50, 1),
                ))
                .unwrap();
            }
        }
        let gif_budget = DecodeBudget {
            max_single_image_bytes: 25_600,
            max_decode_peak_bytes: 26_000,
            max_prefetch_entry_bytes: 12_800,
            ..DecodeBudget::default()
        };
        let ((g_img, g_rep), gif_heap_peak) = crate::alloc_probe::measure_thread_heap_peak(|| {
            decode_image_file_with_budget_report(&tmp_gif, &gif_budget, DecodeRole::Foreground)
                .expect("peak-bounded gif truncation must succeed")
        });
        let _ = std::fs::remove_file(&tmp_gif);
        assert_eq!(g_img.frames.len(), 3);
        assert_eq!(g_rep.retained_bytes, 3 * 6_400);
        assert_eq!(g_rep.inflight_reserved_bytes, 6_400);
        assert!(g_rep.peak_pixel_bytes <= gif_budget.max_decode_peak_bytes);
        assert!(g_img.metadata.preview_note.is_some());

        // 5. True magic-less extension fallback (TGA has no magic bytes at offset 0 ->
        //    `with_guessed_format()` fails and falls back to extension format WITH the same Limits!)
        let tmp_tga_ok = std::env::temp_dir().join("lumina_r2_06_small.tga");
        let tmp_tga_big = std::env::temp_dir().join("lumina_r2_06_big.tga");
        RgbaImage::from_pixel(32, 32, Rgba([10, 20, 30, 255]))
            .save(&tmp_tga_ok)
            .expect("save small tga");
        RgbaImage::from_pixel(512, 512, Rgba([10, 20, 30, 255]))
            .save(&tmp_tga_big)
            .expect("save big tga");
        let tga_budget = DecodeBudget {
            max_single_image_bytes: 512 * 1024,
            max_decode_peak_bytes: 512 * 1024, // 512 KiB: allows 32x32 (4 KiB), rejects 512x512 (1 MiB)
            ..DecodeBudget::default()
        };
        let ((tga_img, tga_rep), tga_ok_heap_peak) =
            crate::alloc_probe::measure_thread_heap_peak(|| {
                decode_image_file_with_budget_report(
                    &tmp_tga_ok,
                    &tga_budget,
                    DecodeRole::Foreground,
                )
                .expect("small magic-less TGA must succeed via limited extension fallback")
            });
        assert_eq!(tga_img.metadata.width, 32);
        assert_eq!(tga_rep.retained_bytes, 32 * 32 * 4);
        let (tga_big_res, tga_big_fail_peak) = crate::alloc_probe::measure_thread_heap_peak(|| {
            decode_image_file_with_budget(&tmp_tga_big, &tga_budget, DecodeRole::Foreground)
        });
        assert!(
            tga_big_res.is_err(),
            "oversized magic-less TGA must still be rejected by limited extension fallback"
        );
        assert!(tga_big_fail_peak < 128 * 1024);
        let _ = std::fs::remove_file(&tmp_tga_ok);
        let _ = std::fs::remove_file(&tmp_tga_big);

        eprintln!(
            "[R2-06 REAL HEAP METRICS]\n  \
             16bit_512_rejected: measured_heap_peak={peak_16bit_fail} B (< 512 KiB, 2 MiB never allocated)\n  \
             disguised_16bit_jpg_rejected: measured_heap_peak={peak_disguised_fail} B\n  \
             misnamed_small_png_as_jpg: retained={} B, inflight_reserved={} B, pixel_peak={} B, measured_heap_peak={fb_heap_peak} B\n  \
             narrow_2049x64_to_1024x32: retained={} B, inflight_reserved={} B, workspace={} B, pixel_peak={} B, measured_heap_peak={narrow_heap_peak} B\n  \
             gif_10f_trunc_3f: retained={} B, inflight_reserved={} B, pixel_peak={} B, measured_heap_peak={gif_heap_peak} B\n  \
             tga_32x32_fallback_ok: retained={} B, inflight_reserved={} B, measured_heap_peak={tga_ok_heap_peak} B\n  \
             tga_512x512_fallback_rejected: measured_heap_peak={tga_big_fail_peak} B",
            fb_rep.retained_bytes,
            fb_rep.inflight_reserved_bytes,
            fb_rep.peak_pixel_bytes,
            n_rep.retained_bytes,
            n_rep.inflight_reserved_bytes,
            n_rep.resize_workspace_bytes,
            n_rep.peak_pixel_bytes,
            g_rep.retained_bytes,
            g_rep.inflight_reserved_bytes,
            g_rep.peak_pixel_bytes,
            tga_rep.retained_bytes,
            tga_rep.inflight_reserved_bytes,
        );
    }
}
