use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::ThemeMode;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub show_checkerboard: bool,
    pub show_info_panel: bool,
    pub window_width: f32,
    pub window_height: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            dark_mode: true,
            show_checkerboard: true,
            show_info_panel: false,
            window_width: 1240.0,
            window_height: 820.0,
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
