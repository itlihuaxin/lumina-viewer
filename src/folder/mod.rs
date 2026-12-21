use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::windows_integration;

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "dib", "ico", "tif", "tiff", "svg",
    "tga", "qoi", "pnm", "ppm", "pgm", "pbm", "hdr", "dds", "exr",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortField {
    #[default]
    Name,
    Modified,
    Created,
    Size,
}

impl SortField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "名称",
            Self::Modified => "修改日期",
            Self::Created => "创建日期",
            Self::Size => "大小",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    pub fn arrow(self) -> &'static str {
        match self {
            Self::Asc => "↑",
            Self::Desc => "↓",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SortOptions {
    pub field: SortField,
    pub direction: SortDirection,
    pub group_by_date: bool,
    pub sync_explorer: bool,
}

impl Default for SortOptions {
    fn default() -> Self {
        Self {
            field: SortField::Name,
            direction: SortDirection::Asc,
            group_by_date: false,
            sync_explorer: true,
        }
    }
}

impl SortOptions {
    pub fn short_label(self, synced_explorer: bool) -> String {
        if synced_explorer {
            return "资源管理器".to_string();
        }
        let base = format!("{}{}", self.field.label(), self.direction.arrow());
        if self.group_by_date {
            format!("{base} · 日期分组")
        } else {
            base
        }
    }
}

pub fn is_supported_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS.contains(&lower.as_str())
}

/// Case-insensitive natural sort fallback for non-Windows & unit tests (`img2.jpg` < `img10.jpg`).
#[allow(dead_code)]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();

    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut a_digits = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        a_digits.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut b_digits = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        b_digits.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let a_trim = a_digits.trim_start_matches('0');
                let b_trim = b_digits.trim_start_matches('0');
                let cmp = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim))
                    .then_with(|| a_digits.len().cmp(&b_digits.len()));
                if cmp != Ordering::Equal {
                    return cmp;
                }
            }
            (Some(ac), Some(bc)) => {
                ai.next();
                bi.next();
                let cmp = ac.to_lowercase().cmp(bc.to_lowercase());
                if cmp != Ordering::Equal {
                    return cmp;
                }
            }
        }
    }
}

/// Computes Windows Explorer / Arke style "Group by Date Modified" bucket relative to `today`.
/// Lower bucket number = newer group shown first (0 = Today, 1 = Yesterday, 2 = Earlier this week, ...).
pub fn date_modified_group_bucket(file_date: NaiveDate, today: NaiveDate) -> u8 {
    if file_date >= today {
        return 0; // 今天
    }
    let yesterday = today - ChronoDuration::days(1);
    if file_date == yesterday {
        return 1; // 昨天
    }
    let days_from_mon = today.weekday().num_days_from_monday() as i64;
    let this_week_start = today - ChronoDuration::days(days_from_mon);
    if file_date >= this_week_start {
        return 2; // 本周早些时候
    }
    let last_week_start = this_week_start - ChronoDuration::days(7);
    if file_date >= last_week_start {
        return 3; // 上周
    }
    if file_date.year() == today.year() && file_date.month() == today.month() {
        return 4; // 本月早些时候
    }
    let (prev_year, prev_month) = if today.month() == 1 {
        (today.year() - 1, 12)
    } else {
        (today.year(), today.month() - 1)
    };
    if file_date.year() == prev_year && file_date.month() == prev_month {
        return 5; // 上个月
    }
    if file_date.year() == today.year() {
        return 6; // 今年早些时候
    }
    if file_date.year() == today.year() - 1 {
        return 7; // 去年
    }
    8 // 更早
}

pub fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    #[cfg(windows)]
    {
        let a_str = a.to_string_lossy().to_lowercase();
        let b_str = b.to_string_lossy().to_lowercase();
        let a_clean = a_str.strip_prefix(r"\\?\").unwrap_or(&a_str);
        let b_clean = b_str.strip_prefix(r"\\?\").unwrap_or(&b_str);
        a_clean == b_clean
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowseDirection {
    #[default]
    Forward,
    Backward,
}

#[derive(Debug, Default, Clone)]
pub struct FolderNavigator {
    pub directory: Option<PathBuf>,
    pub entries: Vec<PathBuf>,
    pub current_index: Option<usize>,
    pub sort_options: SortOptions,
    pub synced_from_explorer: bool,
}

impl FolderNavigator {
    pub fn open_path_with_sort(
        &mut self,
        input: &Path,
        sort_options: SortOptions,
    ) -> Option<PathBuf> {
        self.sort_options = sort_options;
        self.synced_from_explorer = false;

        let resolved = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
        let normalized = strip_verbatim_prefix(&resolved);

        let (dir, target_file) = if normalized.is_dir() {
            (normalized.clone(), None)
        } else {
            let parent = normalized
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (parent, Some(normalized.clone()))
        };

        self.directory = Some(dir.clone());

        // 1. If enabled, check whether an open Windows File Explorer window is currently displaying
        //    this folder/file and reuse its exact live visual order (including custom sort & groups).
        if sort_options.sync_explorer {
            crate::startup_prof::mark("before_query_explorer");
            if let Some(explorer_entries) =
                windows_integration::query_explorer_view_order(&dir, target_file.as_deref())
            {
                crate::startup_prof::mark("after_query_explorer_hit");
                self.entries = explorer_entries;
                self.synced_from_explorer = true;
                if let Some(ref tf) = target_file {
                    if let Some(pos) = self.entries.iter().position(|p| paths_equal(p, tf)) {
                        self.current_index = Some(pos);
                        return self.entries.get(pos).cloned();
                    }
                    self.entries.insert(0, tf.clone());
                    self.current_index = Some(0);
                    return self.entries.first().cloned();
                } else {
                    self.current_index = if self.entries.is_empty() {
                        None
                    } else {
                        Some(0)
                    };
                    return self.entries.first().cloned();
                }
            }
        }

        // 2. Otherwise scan directory and sort according to `sort_options` (Windows StrCmpLogicalW + Date Grouping)
        crate::startup_prof::mark("after_query_explorer_miss_before_scan");
        let mut entries = scan_directory(&dir, sort_options);
        crate::startup_prof::mark("after_scan_directory");

        if let Some(tf) = target_file {
            if let Some(pos) = entries.iter().position(|p| paths_equal(p, &tf)) {
                self.entries = entries;
                self.current_index = Some(pos);
                return self.entries.get(pos).cloned();
            }
            entries.push(tf.clone());
            sort_paths(&mut entries, sort_options);
            let pos = entries
                .iter()
                .position(|p| paths_equal(p, &tf))
                .unwrap_or(0);
            self.entries = entries;
            self.current_index = Some(pos);
            return self.entries.get(pos).cloned();
        }

        self.entries = entries;
        if self.entries.is_empty() {
            self.current_index = None;
            None
        } else {
            self.current_index = Some(0);
            self.entries.first().cloned()
        }
    }

    /// Re-sorts the current folder in-place while preserving the currently viewed image.
    #[allow(dead_code)]
    pub fn apply_sort(&mut self, sort_options: SortOptions) {
        self.sort_options = sort_options;
        let current_path = self.current().cloned();
        let Some(dir) = self.directory.clone() else {
            return;
        };

        self.synced_from_explorer = false;
        if sort_options.sync_explorer {
            if let Some(explorer_entries) =
                windows_integration::query_explorer_view_order(&dir, current_path.as_deref())
            {
                self.entries = explorer_entries;
                self.synced_from_explorer = true;
                if let Some(ref cur) = current_path {
                    self.current_index = self.entries.iter().position(|p| paths_equal(p, cur));
                }
                return;
            }
        }

        sort_paths(&mut self.entries, sort_options);
        if let Some(ref cur) = current_path {
            self.current_index = self.entries.iter().position(|p| paths_equal(p, cur));
        }
    }

    pub fn current(&self) -> Option<&PathBuf> {
        self.current_index.and_then(|i| self.entries.get(i))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn position_display(&self) -> Option<(usize, usize)> {
        self.current_index.map(|i| (i + 1, self.entries.len()))
    }

    pub fn next(&mut self) -> Option<PathBuf> {
        if self.entries.is_empty() {
            return None;
        }
        let next_idx = match self.current_index {
            Some(i) => (i + 1) % self.entries.len(),
            None => 0,
        };
        self.current_index = Some(next_idx);
        self.entries.get(next_idx).cloned()
    }

    pub fn prev(&mut self) -> Option<PathBuf> {
        if self.entries.is_empty() {
            return None;
        }
        let prev_idx = match self.current_index {
            Some(0) | None => self.entries.len() - 1,
            Some(i) => i - 1,
        };
        self.current_index = Some(prev_idx);
        self.entries.get(prev_idx).cloned()
    }

    pub fn first(&mut self) -> Option<PathBuf> {
        if self.entries.is_empty() {
            return None;
        }
        self.current_index = Some(0);
        self.entries.first().cloned()
    }

    pub fn last(&mut self) -> Option<PathBuf> {
        if self.entries.is_empty() {
            return None;
        }
        let idx = self.entries.len() - 1;
        self.current_index = Some(idx);
        self.entries.get(idx).cloned()
    }

    /// Removes the specific `target` path from entries (rather than blindly removing `current_index`)
    /// and returns the next path to display if any remain.
    pub fn remove_path(&mut self, target: &Path) -> Option<PathBuf> {
        let pos = self.entries.iter().position(|p| paths_equal(p, target))?;
        self.entries.remove(pos);
        if self.entries.is_empty() {
            self.current_index = None;
            return None;
        }
        let new_idx = pos.min(self.entries.len() - 1);
        self.current_index = Some(new_idx);
        self.entries.get(new_idx).cloned()
    }

    #[allow(dead_code)]
    pub fn prefetch_targets(&self) -> Vec<PathBuf> {
        self.prefetch_targets_for_direction(BrowseDirection::Forward)
    }

    /// Returns prefetch candidates prioritized along the user's most recent browsing direction
    /// so a 1-slot prefetch budget always prefetches the next likely image when browsing backward
    /// as well as forward (PERF-04).
    pub fn prefetch_targets_for_direction(&self, direction: BrowseDirection) -> Vec<PathBuf> {
        let Some(idx) = self.current_index else {
            return Vec::new();
        };
        let len = self.entries.len();
        if len <= 1 {
            return Vec::new();
        }
        let next1 = (idx + 1) % len;
        let next2 = (idx + 2) % len;
        let prev1 = if idx == 0 { len - 1 } else { idx - 1 };
        let prev2 = if prev1 == 0 { len - 1 } else { prev1 - 1 };

        let candidates = match direction {
            BrowseDirection::Forward => [next1, prev1, next2],
            BrowseDirection::Backward => [prev1, next1, prev2],
        };
        let mut out = Vec::with_capacity(3);
        for c in candidates {
            if c != idx {
                let p = &self.entries[c];
                if !out.contains(p) {
                    out.push(p.clone());
                }
            }
        }
        out
    }
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

struct SortEntry {
    path: PathBuf,
    name: String,
    modified: SystemTime,
    created: SystemTime,
    size: u64,
    date_bucket: u8,
}

fn scan_directory(dir: &Path, opts: SortOptions) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if !is_supported_image(&path) {
                return None;
            }
            let is_file = entry
                .file_type()
                .map(|ft| ft.is_file() || (ft.is_symlink() && path.is_file()))
                .unwrap_or_else(|_| path.is_file());
            if is_file {
                Some(strip_verbatim_prefix(&path))
            } else {
                None
            }
        })
        .collect();
    sort_paths(&mut paths, opts);
    paths
}

fn sort_paths(paths: &mut Vec<PathBuf>, opts: SortOptions) {
    let need_meta = opts.group_by_date || opts.field != SortField::Name;
    if !need_meta {
        paths.sort_by(|a, b| {
            let an = a.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            let ord = windows_integration::compare_names_windows(an, bn);
            match opts.direction {
                SortDirection::Asc => ord,
                SortDirection::Desc => ord.reverse(),
            }
        });
        return;
    }

    let today = Local::now().date_naive();
    let mut entries: Vec<SortEntry> = paths
        .drain(..)
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let meta = fs::metadata(&path).ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            let created = meta
                .as_ref()
                .and_then(|m| m.created().ok())
                .unwrap_or(modified);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let date_bucket = if opts.group_by_date {
                let dt: DateTime<Local> = modified.into();
                date_modified_group_bucket(dt.date_naive(), today)
            } else {
                0
            };
            SortEntry {
                path,
                name,
                modified,
                created,
                size,
                date_bucket,
            }
        })
        .collect();

    entries.sort_by(|a, b| {
        if opts.group_by_date {
            let bucket_cmp = a.date_bucket.cmp(&b.date_bucket);
            if bucket_cmp != Ordering::Equal {
                return bucket_cmp;
            }
        }
        let field_cmp = match opts.field {
            SortField::Name => windows_integration::compare_names_windows(&a.name, &b.name),
            SortField::Modified => a
                .modified
                .cmp(&b.modified)
                .then_with(|| windows_integration::compare_names_windows(&a.name, &b.name)),
            SortField::Created => a
                .created
                .cmp(&b.created)
                .then_with(|| windows_integration::compare_names_windows(&a.name, &b.name)),
            SortField::Size => a
                .size
                .cmp(&b.size)
                .then_with(|| windows_integration::compare_names_windows(&a.name, &b.name)),
        };
        match opts.direction {
            SortDirection::Asc => field_cmp,
            SortDirection::Desc => field_cmp.reverse(),
        }
    });

    paths.extend(entries.into_iter().map(|e| e.path));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_natural_sort_order() {
        let mut names = vec![
            "img10.png",
            "img2.png",
            "img1.png",
            "IMG20.png",
            "img02.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "img1.png",
                "img2.png",
                "img02.png",
                "img10.png",
                "IMG20.png"
            ]
        );
    }

    #[test]
    fn test_supported_extensions() {
        assert!(is_supported_image(Path::new("photo.JPG")));
        assert!(is_supported_image(Path::new("anim.webp")));
        assert!(is_supported_image(Path::new("vector.svg")));
        assert!(!is_supported_image(Path::new("readme.txt")));
    }

    #[test]
    fn test_date_modified_group_buckets() {
        // 2026-12-17 is Thursday
        let today = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
        assert_eq!(date_modified_group_bucket(today, today), 0); // 今天
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(), today),
            1 // 昨天
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(), today),
            2 // 本周早些时候 (Mon)
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(), today),
            3 // 上周
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(), today),
            4 // 本月早些时候
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(), today),
            5 // 上个月
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(), today),
            6 // 今年早些时候
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2025, 8, 1).unwrap(), today),
            7 // 去年
        );
        assert_eq!(
            date_modified_group_bucket(NaiveDate::from_ymd_opt(2023, 1, 1).unwrap(), today),
            8 // 更早
        );
    }

    #[test]
    fn test_perf_04_directional_prefetch_matches_forward_and_backward_browsing() {
        let nav = FolderNavigator {
            directory: Some(PathBuf::from(r"C:\Photos")),
            entries: (0..6)
                .map(|i| PathBuf::from(format!(r"C:\Photos\img_{i}.jpg")))
                .collect(),
            current_index: Some(3),
            sort_options: SortOptions::default(),
            synced_from_explorer: false,
        };

        let fwd = nav.prefetch_targets_for_direction(BrowseDirection::Forward);
        assert_eq!(
            fwd,
            vec![
                PathBuf::from(r"C:\Photos\img_4.jpg"),
                PathBuf::from(r"C:\Photos\img_2.jpg"),
                PathBuf::from(r"C:\Photos\img_5.jpg"),
            ]
        );

        let bwd = nav.prefetch_targets_for_direction(BrowseDirection::Backward);
        assert_eq!(
            bwd,
            vec![
                PathBuf::from(r"C:\Photos\img_2.jpg"),
                PathBuf::from(r"C:\Photos\img_4.jpg"),
                PathBuf::from(r"C:\Photos\img_1.jpg"),
            ]
        );
    }
}
