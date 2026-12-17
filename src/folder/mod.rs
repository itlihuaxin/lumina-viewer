use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "dib", "ico", "tif", "tiff", "svg",
    "tga", "qoi", "pnm", "ppm", "pgm", "pbm", "hdr", "dds", "exr",
];

pub fn is_supported_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS.contains(&lower.as_str())
}

/// Case-insensitive natural sort matching Windows Explorer ordering (`img2.jpg` < `img10.jpg`).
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

fn paths_equal(a: &Path, b: &Path) -> bool {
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

#[derive(Debug, Default, Clone)]
pub struct FolderNavigator {
    pub directory: Option<PathBuf>,
    pub entries: Vec<PathBuf>,
    pub current_index: Option<usize>,
}

impl FolderNavigator {
    pub fn open_path(&mut self, input: &Path) -> Option<PathBuf> {
        let resolved = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
        // Strip Windows verbatim prefix `\\?\` when possible for cleaner UI display & explorer compatibility
        let normalized = strip_verbatim_prefix(&resolved);

        if normalized.is_dir() {
            self.directory = Some(normalized.clone());
            self.entries = scan_directory(&normalized);
            if self.entries.is_empty() {
                self.current_index = None;
                return None;
            }
            self.current_index = Some(0);
            return self.entries.first().cloned();
        }

        let parent = normalized
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        self.directory = Some(parent.clone());
        let mut entries = scan_directory(&parent);

        if let Some(pos) = entries.iter().position(|p| paths_equal(p, &normalized)) {
            self.entries = entries;
            self.current_index = Some(pos);
            return self.entries.get(pos).cloned();
        }

        // File might be an image with unusual extension or newly created: include it directly
        entries.push(normalized.clone());
        sort_paths_naturally(&mut entries);
        let pos = entries
            .iter()
            .position(|p| paths_equal(p, &normalized))
            .unwrap_or(0);
        self.entries = entries;
        self.current_index = Some(pos);
        self.entries.get(pos).cloned()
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

    /// Removes the current entry (e.g. after deleting to Recycle Bin) and returns the next path to display.
    pub fn remove_current(&mut self) -> Option<PathBuf> {
        let idx = self.current_index?;
        if idx >= self.entries.len() {
            return None;
        }
        self.entries.remove(idx);
        if self.entries.is_empty() {
            self.current_index = None;
            return None;
        }
        let new_idx = idx.min(self.entries.len() - 1);
        self.current_index = Some(new_idx);
        self.entries.get(new_idx).cloned()
    }

    /// Returns neighbor image paths in priority order for background speculative prefetching.
    pub fn prefetch_targets(&self) -> Vec<PathBuf> {
        let Some(idx) = self.current_index else {
            return Vec::new();
        };
        let len = self.entries.len();
        if len <= 1 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(3);
        let candidates = [
            (idx + 1) % len,
            if idx == 0 { len - 1 } else { idx - 1 },
            (idx + 2) % len,
        ];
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

fn scan_directory(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read_dir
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
    sort_paths_naturally(&mut files);
    files
}

fn sort_paths_naturally(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        natural_cmp(an, bn)
    });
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
}
