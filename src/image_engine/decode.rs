use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, ImageFormat, ImageReader, RgbaImage, imageops};

use crate::image_engine::metadata::{read_exif_summary, read_file_basic_info};
use crate::model::{ImageMetadata, Rotation, TransformState};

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

pub fn decode_image_file(path: &Path) -> Result<DecodedImage, String> {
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
        return decode_svg_file(path, file_name, file_size, modified_time);
    }

    let raw_bytes = fs::read(path).map_err(|e| format!("无法读取文件: {e}"))?;
    let exif = read_exif_summary(path);
    let exif_orientation = exif.as_ref().and_then(|e| e.orientation).unwrap_or(1);

    let detected_format = ImageReader::new(Cursor::new(&raw_bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.format())
        .or_else(|| ImageFormat::from_extension(&ext));

    // Handle animated GIF
    if detected_format == Some(ImageFormat::Gif) {
        if let Ok(decoded) = decode_animated_gif(
            &raw_bytes,
            path,
            file_name.clone(),
            file_size,
            modified_time.clone(),
            exif.clone(),
        ) {
            return Ok(decoded);
        }
    }

    // Handle animated WebP
    if detected_format == Some(ImageFormat::WebP) {
        if let Ok(Some(decoded)) = decode_animated_webp(
            &raw_bytes,
            path,
            file_name.clone(),
            file_size,
            modified_time.clone(),
            exif.clone(),
        ) {
            return Ok(decoded);
        }
    }

    // Decode static raster image
    let reader = ImageReader::new(Cursor::new(&raw_bytes))
        .with_guessed_format()
        .map_err(|e| format!("无法识别图片格式: {e}"))?;

    let format_name = detected_format
        .map(format_display_name)
        .unwrap_or_else(|| ext.to_ascii_uppercase());

    let mut dyn_img = reader
        .decode()
        .or_else(|_| {
            // Fallback: try format hinted by file extension if magic header guess failed
            if let Some(fmt) = ImageFormat::from_extension(&ext) {
                image::load_from_memory_with_format(&raw_bytes, fmt)
            } else {
                image::load_from_memory(&raw_bytes)
            }
        })
        .map_err(|e| format!("解码图片失败: {e}"))?;

    dyn_img = apply_exif_orientation(dyn_img, exif_orientation);
    let has_alpha = dyn_img.color().has_alpha();
    let rgba = dyn_img.to_rgba8();
    let (width, height) = rgba.dimensions();

    Ok(DecodedImage {
        frames: vec![DecodedFrame { rgba, delay_ms: 0 }],
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name,
            width,
            height,
            frame_count: 1,
            is_animated: false,
            has_alpha,
            modified_time,
            exif,
        },
    })
}

fn decode_animated_gif(
    raw_bytes: &[u8],
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
    exif: Option<crate::model::ExifSummary>,
) -> Result<DecodedImage, String> {
    let decoder = GifDecoder::new(Cursor::new(raw_bytes)).map_err(|e| e.to_string())?;
    let frames_iter = decoder.into_frames();
    let mut frames = Vec::new();
    for frame_res in frames_iter {
        let frame = frame_res.map_err(|e| e.to_string())?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = if den == 0 {
            100
        } else {
            let ms = (num as f32 / den as f32).round() as u32;
            if ms < 16 { 100 } else { ms }
        };
        frames.push(DecodedFrame {
            rgba: frame.into_buffer(),
            delay_ms,
        });
    }
    if frames.is_empty() {
        return Err("GIF 未包含有效帧".to_string());
    }
    let (width, height) = frames[0].rgba.dimensions();
    let frame_count = frames.len();
    let is_animated = frame_count > 1;
    Ok(DecodedImage {
        frames,
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name: if is_animated {
                "GIF (动图)".to_string()
            } else {
                "GIF".to_string()
            },
            width,
            height,
            frame_count,
            is_animated,
            has_alpha: true,
            modified_time,
            exif,
        },
    })
}

fn decode_animated_webp(
    raw_bytes: &[u8],
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
    exif: Option<crate::model::ExifSummary>,
) -> Result<Option<DecodedImage>, String> {
    let decoder = WebPDecoder::new(Cursor::new(raw_bytes)).map_err(|e| e.to_string())?;
    if !decoder.has_animation() {
        return Ok(None);
    }
    let mut frames = Vec::new();
    for frame_res in decoder.into_frames() {
        let frame = frame_res.map_err(|e| e.to_string())?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = if den == 0 {
            80
        } else {
            let ms = (num as f32 / den as f32).round() as u32;
            if ms < 16 { 80 } else { ms }
        };
        frames.push(DecodedFrame {
            rgba: frame.into_buffer(),
            delay_ms,
        });
    }
    if frames.len() <= 1 {
        return Ok(None);
    }
    let (width, height) = frames[0].rgba.dimensions();
    let frame_count = frames.len();
    Ok(Some(DecodedImage {
        frames,
        metadata: ImageMetadata {
            path: path.to_path_buf(),
            file_name,
            file_size,
            format_name: "WebP (动图)".to_string(),
            width,
            height,
            frame_count,
            is_animated: true,
            has_alpha: true,
            modified_time,
            exif,
        },
    }))
}

fn decode_svg_file(
    path: &Path,
    file_name: String,
    file_size: u64,
    modified_time: Option<String>,
) -> Result<DecodedImage, String> {
    let svg_data = fs::read(path).map_err(|e| format!("无法读取 SVG: {e}"))?;
    let mut opts = usvg::Options::default();
    opts.resources_dir = path.parent().map(Path::to_path_buf);
    let tree =
        usvg::Tree::from_data(&svg_data, &opts).map_err(|e| format!("解析 SVG 失败: {e}"))?;

    let svg_size = tree.size();
    let src_w = svg_size.width().max(1.0);
    let src_h = svg_size.height().max(1.0);

    // Render vector graphics crisply at high target resolution (up to 2048px on longest edge)
    let max_dim = src_w.max(src_h);
    let scale = if max_dim < 1600.0 {
        (1600.0 / max_dim).min(8.0)
    } else if max_dim > 4096.0 {
        4096.0 / max_dim
    } else {
        1.0
    };

    let target_w = ((src_w * scale).round() as u32).clamp(1, 4096);
    let target_h = ((src_h * scale).round() as u32).clamp(1, 4096);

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
            frame_count: 1,
            is_animated: false,
            has_alpha: true,
            modified_time,
            exif: None,
        },
    })
}

fn apply_exif_orientation(img: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

pub fn apply_transform(rgba: &RgbaImage, transform: TransformState) -> RgbaImage {
    if transform.is_identity() {
        return rgba.clone();
    }
    let mut out = match transform.rotation {
        Rotation::Deg0 => rgba.clone(),
        Rotation::Deg90 => imageops::rotate90(rgba),
        Rotation::Deg180 => imageops::rotate180(rgba),
        Rotation::Deg270 => imageops::rotate270(rgba),
    };
    if transform.flip_h {
        imageops::flip_horizontal_in_place(&mut out);
    }
    if transform.flip_v {
        imageops::flip_vertical_in_place(&mut out);
    }
    out
}

/// Converts straight RGBA pixel bytes into BGRA ordering (required by GPUI `RenderImage`).
pub fn rgba_to_bgra(rgba: &RgbaImage) -> RgbaImage {
    let mut bgra = rgba.clone();
    for px in bgra.as_mut().chunks_exact_mut(4) {
        px.swap(0, 2);
    }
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

/// Used for opening a single file handle quickly if needed in tests or metadata checks.
#[allow(dead_code)]
pub fn file_readable(path: &Path) -> bool {
    File::open(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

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
}
