use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::disk_info::{format_duration, list_available_drives};
use crate::error::{DiskTestError, Result};
use crate::file_analyzer::FileAnalyzer;
use crate::patterns::{PatternType, PATTERN_SEQUENCE};
use crate::settings::ScanDepth;

pub const SESSION_FILENAME: &str = "disktest_session.json";
pub const SESSION_VERSION: u32 = 1;

/// Ein einzelner Fehler-Eintrag in der Session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionError {
    pub file: String,
    pub pattern: String,
    pub phase: String,
    pub message: String,
    #[serde(default)]
    pub timestamp: String,
}

impl SessionError {
    pub fn new(
        file: impl Into<String>,
        pattern: impl Into<String>,
        phase: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            file: file.into(),
            pattern: pattern.into(),
            phase: phase.into(),
            message: message.into(),
            timestamp: Local::now().to_rfc3339(),
        }
    }
}

/// Vollständiger Zustand einer Test-Session (JSON-kompatibel mit Python Version 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionData {
    // Konfiguration
    pub target_path: String,
    pub file_size_gb: f64,
    pub total_size_gb: f64,
    pub file_count: usize,

    // Aktueller Fortschritt
    #[serde(default)]
    pub current_pattern_index: usize,
    #[serde(default = "default_pattern_name")]
    pub current_pattern_name: String,
    #[serde(default)]
    pub current_file_index: usize,
    #[serde(default = "default_phase")]
    pub current_phase: String,
    #[serde(default)]
    pub current_chunk_index: usize,
    /// Chunk-Größe in Bytes (optional für Abwärtskompatibilität mit älteren Sessions).
    #[serde(default)]
    pub chunk_size: Option<usize>,

    // Reproduzierbarkeit
    #[serde(default)]
    pub random_seed: u64,

    // Pattern-Auswahl
    #[serde(default)]
    pub selected_patterns: Vec<String>,
    #[serde(default)]
    pub completed_patterns: Vec<String>,

    // Pattern-Mapping pro Datei (0-basierter Index -> Pattern-Code)
    #[serde(default)]
    pub file_patterns: HashMap<usize, String>,

    // Fehler-Tracking
    #[serde(default)]
    pub errors: Vec<SessionError>,

    // Zeitstempel
    #[serde(default)]
    pub start_time: String,
    #[serde(default)]
    pub elapsed_seconds: f64,

    // Metadaten
    #[serde(default = "default_version")]
    pub version: u32,
}

fn default_pattern_name() -> String {
    "00".to_string()
}

fn default_phase() -> String {
    "write".to_string()
}

fn default_version() -> u32 {
    SESSION_VERSION
}

impl SessionData {
    /// Erstellt eine neue `SessionData` mit Standardwerten.
    pub fn new(
        target_path: impl Into<String>,
        file_size_gb: f64,
        total_size_gb: f64,
        file_count: usize,
        selected_patterns: Vec<PatternType>,
        random_seed: u64,
    ) -> Self {
        let selected_codes: Vec<String> = selected_patterns
            .iter()
            .map(|p| p.as_code().to_string())
            .collect();
        let first_pattern = selected_codes
            .first()
            .cloned()
            .unwrap_or_else(default_pattern_name);

        Self {
            target_path: target_path.into(),
            file_size_gb,
            total_size_gb,
            file_count,
            current_pattern_index: 0,
            current_pattern_name: first_pattern,
            current_file_index: 0,
            current_phase: "write".to_string(),
            current_chunk_index: 0,
            chunk_size: None,
            random_seed,
            selected_patterns: selected_codes,
            completed_patterns: Vec::new(),
            file_patterns: HashMap::new(),
            errors: Vec::new(),
            start_time: Local::now().to_rfc3339(),
            elapsed_seconds: 0.0,
            version: SESSION_VERSION,
        }
    }

    /// Normalisiert Felder älterer Python-Sessions (`"RANDOM"` -> `"RND"`, leeres `current_pattern_name`, etc.).
    pub fn normalize_legacy_fields(&mut self) {
        if self.start_time.is_empty() {
            self.start_time = Local::now().to_rfc3339();
        }
        if self.current_pattern_name.is_empty() {
            let code = PATTERN_SEQUENCE
                .get(self.current_pattern_index)
                .map(|p| p.as_code())
                .unwrap_or("00");
            self.current_pattern_name = code.to_string();
        } else if self.current_pattern_name.eq_ignore_ascii_case("RANDOM") {
            self.current_pattern_name = "RND".to_string();
        }
        for code in &mut self.selected_patterns {
            if code.eq_ignore_ascii_case("RANDOM") {
                *code = "RND".to_string();
            }
        }
        for code in &mut self.completed_patterns {
            if code.eq_ignore_ascii_case("RANDOM") {
                *code = "RND".to_string();
            }
        }
        if self.selected_patterns.is_empty() {
            self.selected_patterns = PATTERN_SEQUENCE
                .iter()
                .map(|p| p.as_code().to_string())
                .collect();
        }
    }

    /// Fügt einen Fehler hinzu.
    pub fn add_error(
        &mut self,
        file: impl Into<String>,
        pattern: impl Into<String>,
        phase: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.errors
            .push(SessionError::new(file, pattern, phase, message));
    }

    /// Gibt die ausgewählten Patterns als `Vec<PatternType>` zurück.
    pub fn parsed_selected_patterns(&self) -> Vec<PatternType> {
        let mut parsed = Vec::new();
        for code in &self.selected_patterns {
            if let Some(p) = PatternType::from_code(code) {
                if !parsed.contains(&p) {
                    parsed.push(p);
                }
            }
        }
        if parsed.is_empty() {
            PATTERN_SEQUENCE.to_vec()
        } else {
            parsed
        }
    }

    /// Berechnet den Gesamtfortschritt (0.0..=100.0).
    pub fn get_progress_percentage(&self) -> f64 {
        let selected_set: HashSet<String> = if self.selected_patterns.is_empty() {
            PATTERN_SEQUENCE
                .iter()
                .map(|p| p.as_code().to_ascii_uppercase())
                .collect()
        } else {
            self.selected_patterns
                .iter()
                .map(|c| c.to_ascii_uppercase())
                .collect()
        };
        let total_phases = selected_set.len() * 2;
        if total_phases == 0 {
            return 0.0;
        }

        let completed_set: HashSet<String> = self
            .completed_patterns
            .iter()
            .map(|c| c.to_ascii_uppercase())
            .filter(|c| selected_set.contains(c))
            .collect();
        let completed_phases = completed_set.len() * 2;

        let current_upper = self.current_pattern_name.to_ascii_uppercase();
        let current_pattern_phases = if completed_set.contains(&current_upper) {
            0
        } else if self.current_phase == "verify" {
            1
        } else {
            0
        };

        let phase_progress = if completed_set.contains(&current_upper) {
            0.0
        } else if self.file_count > 0 {
            (self.current_file_index as f64 / self.file_count as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let total_completed =
            completed_phases as f64 + current_pattern_phases as f64 + phase_progress;
        ((total_completed / total_phases as f64) * 100.0).clamp(0.0, 100.0)
    }

    /// Formatiert die bisher verstrichene Zeit (`"Xh Ym Zs"`).
    pub fn get_elapsed_time_formatted(&self) -> String {
        format_duration(self.elapsed_seconds)
    }
}

/// Verwaltet das atomare Speichern und Laden von `disktest_session.json`.
#[derive(Debug, Clone)]
pub struct SessionManager {
    session_path: PathBuf,
}

impl SessionManager {
    pub fn new(session_dir: impl AsRef<Path>) -> Self {
        Self {
            session_path: session_dir.as_ref().join(SESSION_FILENAME),
        }
    }

    pub fn session_path(&self) -> &Path {
        &self.session_path
    }

    pub fn exists(&self) -> bool {
        self.session_path.exists()
    }

    /// Atomares Speichern: schreibt PID-spezifische `.tmp`, ruft `sync_all()`, ersetzt per `fs::rename`.
    pub fn save(&self, data: &SessionData) -> Result<()> {
        if let Some(parent) = self.session_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let temp_path = self
            .session_path
            .with_file_name(format!("{SESSION_FILENAME}.{}.tmp", std::process::id()));
        let json = serde_json::to_string_pretty(data)?;

        let write_result = (|| -> Result<()> {
            let mut file = File::create(&temp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp_path, &self.session_path)?;
            Ok(())
        })();

        if write_result.is_err() && temp_path.exists() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }

    /// Lädt und validiert `disktest_session.json`.
    pub fn load(&self) -> Result<SessionData> {
        if !self.exists() {
            return Err(DiskTestError::Session(format!(
                "Session-Datei nicht gefunden: {}",
                self.session_path.display()
            )));
        }

        let raw = fs::read_to_string(&self.session_path)?;
        let mut data: SessionData = serde_json::from_str(&raw)?;
        if data.version != SESSION_VERSION {
            return Err(DiskTestError::UnknownSessionVersion(data.version));
        }
        data.normalize_legacy_fields();
        Ok(data)
    }

    /// Löscht die Session-Datei, falls vorhanden.
    pub fn delete(&self) -> Result<()> {
        if self.exists() {
            fs::remove_file(&self.session_path)?;
        }
        Ok(())
    }
}

/// Ergebnis des Session-/Orphan-Scans über Laufwerke.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ScannedSession {
    ActiveSession {
        path: PathBuf,
        progress_percent: f64,
        pattern_name: String,
        error_count: usize,
        file_count: usize,
        last_modified: Option<String>,
    },
    OrphanedFiles {
        path: PathBuf,
        file_count: usize,
        detected_pattern: Option<String>,
        total_size_gb: f64,
        last_modified: Option<String>,
    },
}

impl ScannedSession {
    pub fn path(&self) -> &Path {
        match self {
            ScannedSession::ActiveSession { path, .. }
            | ScannedSession::OrphanedFiles { path, .. } => path,
        }
    }
}

fn format_mtime(path: &Path) -> Option<String> {
    let mtime: SystemTime = fs::metadata(path).ok()?.modified().ok()?;
    let dt: DateTime<Local> = mtime.into();
    Some(dt.format("%Y-%m-%d %H:%M:%S").to_string())
}

/// Prüft ein einzelnes Verzeichnis auf eine aktive Session oder verwaiste Testdateien.
pub fn check_path_for_session(
    path: &Path,
    expected_file_size_bytes: u64,
    chunk_size: usize,
) -> Option<ScannedSession> {
    if !path.exists() || !path.is_dir() {
        return None;
    }

    let manager = SessionManager::new(path);
    if manager.exists() {
        if let Ok(data) = manager.load() {
            let pattern_name = PatternType::from_code(&data.current_pattern_name)
                .map(|p| p.display_name().to_string())
                .unwrap_or_else(|| data.current_pattern_name.clone());
            return Some(ScannedSession::ActiveSession {
                path: path.to_path_buf(),
                progress_percent: data.get_progress_percentage(),
                pattern_name,
                error_count: data.errors.len(),
                file_count: data.file_count,
                last_modified: format_mtime(manager.session_path()),
            });
        }
    }

    if let Ok(analyzer) = FileAnalyzer::new(path, expected_file_size_bytes, chunk_size) {
        let results = analyzer.analyze_existing_files();
        if !results.is_empty() {
            let total_size: u64 = results.iter().map(|r| r.actual_size).sum();
            let detected_pattern = analyzer
                .estimate_current_pattern(&results)
                .map(|(p, _)| p.display_name().to_string());
            let newest_mtime = results
                .iter()
                .filter_map(|r| fs::metadata(&r.filepath).ok()?.modified().ok())
                .max()
                .map(|m| {
                    let dt: DateTime<Local> = m.into();
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                });
            return Some(ScannedSession::OrphanedFiles {
                path: path.to_path_buf(),
                file_count: results.len(),
                detected_pattern,
                total_size_gb: total_size as f64 / (1024.0 * 1024.0 * 1024.0),
                last_modified: newest_mtime,
            });
        }
    }

    None
}

/// Scannt zuletzt verwendete Pfade und verfügbare Laufwerke bis zur gewünschten Tiefe.
pub fn scan_drives_for_sessions(
    recent_paths: &[String],
    depth: ScanDepth,
    timeout_ms: u64,
    expected_file_size_bytes: u64,
    chunk_size: usize,
) -> Vec<ScannedSession> {
    let start = Instant::now();
    let mut found = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let timed_out = |start: Instant| start.elapsed().as_millis() as u64 > timeout_ms;

    // 1. Schneller Scan der Recent-Pfade
    for raw in recent_paths {
        let p = PathBuf::from(raw);
        let key = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if !seen.insert(key) {
            continue;
        }
        if let Some(s) = check_path_for_session(&p, expected_file_size_bytes, chunk_size) {
            found.push(s);
        }
    }

    // 2. Laufwerke bis zur gewünschten Tiefe scannen
    for drive in list_available_drives() {
        if timed_out(start) {
            break;
        }

        let key = fs::canonicalize(&drive).unwrap_or_else(|_| drive.clone());
        if seen.insert(key) {
            if let Some(s) = check_path_for_session(&drive, expected_file_size_bytes, chunk_size) {
                found.push(s);
            }
        }

        if matches!(depth, ScanDepth::OneLevel | ScanDepth::TwoLevels) {
            let Ok(entries) = fs::read_dir(&drive) else {
                continue;
            };
            for entry in entries.flatten() {
                if timed_out(start) {
                    break;
                }
                let subpath = entry.path();
                if !subpath.is_dir() {
                    continue;
                }
                let key = fs::canonicalize(&subpath).unwrap_or_else(|_| subpath.clone());
                if seen.insert(key) {
                    if let Some(s) =
                        check_path_for_session(&subpath, expected_file_size_bytes, chunk_size)
                    {
                        found.push(s);
                    }
                }

                if depth == ScanDepth::TwoLevels {
                    if let Ok(subentries) = fs::read_dir(&subpath) {
                        for subentry in subentries.flatten() {
                            if timed_out(start) {
                                break;
                            }
                            let subsub = subentry.path();
                            if !subsub.is_dir() {
                                continue;
                            }
                            let key =
                                fs::canonicalize(&subsub).unwrap_or_else(|_| subsub.clone());
                            if seen.insert(key) {
                                if let Some(s) = check_path_for_session(
                                    &subsub,
                                    expected_file_size_bytes,
                                    chunk_size,
                                ) {
                                    found.push(s);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_save_load_and_progress() {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(dir.path());
        assert!(!manager.exists());

        let mut session = SessionData::new(
            dir.path().to_string_lossy(),
            1.0,
            10.0,
            10,
            PATTERN_SEQUENCE.to_vec(),
            123456,
        );
        session.current_pattern_name = "FF".to_string();
        session.completed_patterns = vec!["00".to_string()];
        session.current_phase = "verify".to_string();
        session.current_file_index = 5;
        session.add_error("disktest_003.dat", "FF", "verify", "Mismatch");
        session.elapsed_seconds = 3661.0;

        // 1 pattern completed (2 phases) + verify phase (1 phase) + 0.5 file = 3.5 / 10 = 35%
        assert!((session.get_progress_percentage() - 35.0).abs() < 0.01);
        assert_eq!(session.get_elapsed_time_formatted(), "1h 1m 1s");

        manager.save(&session).unwrap();
        assert!(manager.exists());

        let loaded = manager.load().unwrap();
        assert_eq!(loaded.file_count, 10);
        assert_eq!(loaded.random_seed, 123456);
        assert_eq!(loaded.errors.len(), 1);
        assert_eq!(loaded.errors[0].file, "disktest_003.dat");

        manager.delete().unwrap();
        assert!(!manager.exists());
    }

    #[test]
    fn test_python_legacy_session_json_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_json = r#"{
            "target_path": "D:\\",
            "file_size_gb": 1.0,
            "total_size_gb": 50.0,
            "file_count": 50,
            "current_pattern_index": 2,
            "current_pattern_name": "RANDOM",
            "current_file_index": 23,
            "current_phase": "verify",
            "current_chunk_index": 48,
            "random_seed": 123456789,
            "selected_patterns": ["00", "FF", "RANDOM"],
            "completed_patterns": ["00"],
            "file_patterns": {"0": "00", "1": "FF"},
            "errors": [{"file": "disktest_015.dat", "pattern": "FF", "phase": "verify", "message": "Mismatch"}],
            "start_time": "2024-12-07T14:30:00",
            "elapsed_seconds": 3600.5,
            "version": 1
        }"#;
        fs::write(dir.path().join(SESSION_FILENAME), legacy_json).unwrap();

        let manager = SessionManager::new(dir.path());
        let loaded = manager.load().unwrap();
        assert_eq!(loaded.current_pattern_name, "RND");
        assert_eq!(loaded.selected_patterns, vec!["00", "FF", "RND"]);
        assert_eq!(loaded.file_patterns.get(&1).map(String::as_str), Some("FF"));
        assert_eq!(loaded.errors.len(), 1);
    }

    #[test]
    fn test_progress_percentage_deduplicates_and_filters_completed() {
        let mut session = SessionData::new(
            ".",
            1.0,
            2.0,
            2,
            vec![PatternType::Zero, PatternType::One],
            1,
        );
        // Duplicate "00" and unrelated "AA" (not in selected_patterns) must be ignored
        session.completed_patterns = vec!["00".to_string(), "00".to_string(), "AA".to_string()];
        session.current_pattern_name = "FF".to_string();
        session.current_phase = "write".to_string();
        session.current_file_index = 1; // 0.5 of phase
        // 2 phases done (00) + 0.5 phase (FF write) = 2.5 / 4 = 62.5%
        assert!((session.get_progress_percentage() - 62.5).abs() < 0.01);
    }
}
