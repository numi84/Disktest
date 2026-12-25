use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

use chrono::Local;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Suchtiefe für automatisches Session-Scanning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanDepth {
    RootOnly,
    #[default]
    OneLevel,
    TwoLevels,
}

/// Farbschema für die GUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Eintrag in der Recent-Sessions-Liste.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentSession {
    pub path: String,
    pub last_used: String,
}

/// Persistente Benutzereinstellungen (`settings.json` im Config-Verzeichnis des Systems).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub last_target_path: String,
    #[serde(default)]
    pub recent_sessions: Vec<RecentSession>,
    #[serde(default = "default_recent_max")]
    pub recent_sessions_max: usize,
    #[serde(default = "default_true")]
    pub session_scan_enabled: bool,
    #[serde(default)]
    pub session_scan_depth: ScanDepth,
    #[serde(default = "default_timeout_ms")]
    pub session_scan_timeout_ms: u64,
    #[serde(default)]
    pub theme: ThemeMode,
}

fn default_recent_max() -> usize {
    10
}

fn default_true() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    5000
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            last_target_path: String::new(),
            recent_sessions: Vec::new(),
            recent_sessions_max: default_recent_max(),
            session_scan_enabled: true,
            session_scan_depth: ScanDepth::OneLevel,
            session_scan_timeout_ms: default_timeout_ms(),
            theme: ThemeMode::System,
        }
    }
}

impl AppSettings {
    /// Pfad zur `settings.json`.
    pub fn config_path() -> Option<PathBuf> {
        ProjectDirs::from("com", "DiskTest", "DiskTest")
            .map(|dirs| dirs.config_dir().join("settings.json"))
    }

    /// Lädt gespeicherte Einstellungen oder gibt Standardwerte zurück.
    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Speichert Einstellungen atomar als JSON (PID-spezifische Temp-Datei + `sync_all`).
    pub fn save(&self) -> Result<()> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.json");
        let tmp = path.with_file_name(format!("{filename}.{}.tmp", std::process::id()));
        let json = serde_json::to_string_pretty(self)?;

        let write_result = (|| -> Result<()> {
            let mut file = File::create(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &path)?;
            Ok(())
        })();

        if write_result.is_err() && tmp.exists() {
            let _ = fs::remove_file(&tmp);
        }
        write_result
    }

    /// Speichert den zuletzt verwendeten Pfad.
    pub fn set_last_path(&mut self, path: impl Into<String>) {
        let p = path.into();
        if !p.is_empty() {
            self.last_target_path = p;
        }
    }

    /// Fügt einen Pfad an den Anfang der Recent-Sessions-Liste ein.
    pub fn add_recent_session(&mut self, path: impl Into<String>) {
        let path_str = path.into();
        self.recent_sessions.retain(|s| s.path != path_str);
        self.recent_sessions.insert(
            0,
            RecentSession {
                path: path_str,
                last_used: Local::now().to_rfc3339(),
            },
        );
        let max_len = self.recent_sessions_max.max(1);
        self.recent_sessions.truncate(max_len);
    }

    /// Gibt alle Recent-Session-Pfade zurück.
    pub fn recent_session_paths(&self) -> Vec<String> {
        self.recent_sessions.iter().map(|s| s.path.clone()).collect()
    }
}
