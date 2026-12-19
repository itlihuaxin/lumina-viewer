use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::folder::{SortDirection, SortField, SortOptions, strip_verbatim_prefix};
use crate::model::ThemeMode;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub show_checkerboard: bool,
    pub show_info_panel: bool,
    pub fast_standby: bool,
    pub window_width: f32,
    pub window_height: f32,
    pub default_sort: SortOptions,
    pub folder_sorts: HashMap<String, SortOptions>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            dark_mode: true,
            show_checkerboard: true,
            show_info_panel: false,
            fast_standby: true,
            window_width: 1240.0,
            window_height: 820.0,
            default_sort: SortOptions::default(),
            folder_sorts: HashMap::new(),
        }
    }
}

impl AppConfig {
    pub fn theme_mode(&self) -> ThemeMode {
        if self.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        }
    }

    pub fn sort_for_directory(&self, dir: &Path) -> SortOptions {
        let key = normalize_dir_key(dir);
        if let Some(&saved) = self.folder_sorts.get(&key) {
            return saved;
        }
        // Windows 11 Explorer & Arke default the Downloads folder to "Group by Date Modified + Name Asc".
        if is_downloads_dir(dir) {
            return SortOptions {
                field: SortField::Name,
                direction: SortDirection::Asc,
                group_by_date: true,
                sync_explorer: self.default_sort.sync_explorer,
            };
        }
        self.default_sort
    }

    pub fn set_sort_for_directory(&mut self, dir: &Path, opts: SortOptions) {
        let key = normalize_dir_key(dir);
        self.folder_sorts.insert(key, opts);
        // Keep map bounded
        if self.folder_sorts.len() > 128 {
            if let Some(first_key) = self.folder_sorts.keys().next().cloned() {
                if first_key != normalize_dir_key(dir) {
                    self.folder_sorts.remove(&first_key);
                }
            }
        }
        self.save();
    }

    pub fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("LuminaViewer").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

fn normalize_dir_key(dir: &Path) -> String {
    let cleaned = strip_verbatim_prefix(dir);
    #[cfg(windows)]
    {
        cleaned
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        cleaned.to_string_lossy().trim_end_matches('/').to_string()
    }
}

fn is_downloads_dir(dir: &Path) -> bool {
    let Some(dl) = dirs::download_dir() else {
        return false;
    };
    normalize_dir_key(dir) == normalize_dir_key(&dl)
}
