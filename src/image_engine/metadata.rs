use std::fs;
use std::io::Cursor;
use std::path::Path;

use chrono::{DateTime, Local};
use exif::{In, Tag};

use crate::model::ExifSummary;

pub fn read_file_basic_info(path: &Path) -> (u64, Option<String>) {
    match fs::metadata(path) {
        Ok(meta) => {
            let size = meta.len();
            let modified = meta.modified().ok().map(|sys_time| {
                let dt: DateTime<Local> = sys_time.into();
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            });
            (size, modified)
        }
        Err(_) => (0, None),
    }
}

/// Parses EXIF directly from the already-read in-memory file bytes (avoiding a redundant disk open).
pub fn read_exif_summary_from_bytes(raw_bytes: &[u8]) -> Option<ExifSummary> {
    let mut reader = Cursor::new(raw_bytes);
    let exif_data = exif::Reader::new().read_from_container(&mut reader).ok()?;

    let field_str = |tag: Tag| -> Option<String> {
        exif_data
            .get_field(tag, In::PRIMARY)
            .map(|f| f.display_value().with_unit(&exif_data).to_string())
            .map(|s| s.trim_matches('"').trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let orientation = exif_data
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0));

    let summary = ExifSummary {
        camera_make: field_str(Tag::Make),
        camera_model: field_str(Tag::Model),
        lens_model: field_str(Tag::LensModel),
        date_taken: field_str(Tag::DateTimeOriginal).or_else(|| field_str(Tag::DateTime)),
        exposure_time: field_str(Tag::ExposureTime),
        f_number: field_str(Tag::FNumber),
        iso: field_str(Tag::PhotographicSensitivity),
        focal_length: field_str(Tag::FocalLength),
        software: field_str(Tag::Software),
        color_space: field_str(Tag::ColorSpace),
        orientation,
    };

    if summary.is_empty() && summary.orientation.is_none() {
        None
    } else {
        Some(summary)
    }
}
