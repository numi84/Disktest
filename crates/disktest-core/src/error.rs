use std::path::PathBuf;
use thiserror::Error;

/// Zentrale Fehler-Enumeration für disktest-core.
#[derive(Debug, Error)]
pub enum DiskTestError {
    #[error("Ungültiger Pfad: {0}")]
    InvalidPath(PathBuf),

    #[error("Pfad ist kein Verzeichnis: {0}")]
    NotADirectory(PathBuf),

    #[error("Pfad ist nicht beschreibbar: {0}")]
    NotWritable(PathBuf),

    #[error("Ungültige Konfiguration: {0}")]
    InvalidConfig(String),

    #[error("Ungültiger Dateiindex: {0}")]
    InvalidFileIndex(String),

    #[error("Zu viele Dateien ({count}), Maximum ist {max}. Tipp: Größere Dateigröße verwenden.")]
    TooManyFiles { count: usize, max: usize },

    #[error("Nicht genügend Speicherplatz: angefordert {requested}, verfügbar {available}")]
    InsufficientSpace {
        requested: String,
        available: String,
    },

    #[error("Laufwerk voll: {0}")]
    DiskFull(String),

    #[error("Kritischer Laufwerksfehler: {0}")]
    DriveError(String),

    #[error("Unbekannte Session-Version: {0}")]
    UnknownSessionVersion(u32),

    #[error("Ungültiges Session-JSON: {0}")]
    InvalidSessionJson(#[from] serde_json::Error),

    #[error("Session-Fehler: {0}")]
    Session(String),

    #[error("Recovery-Fehler: {0}")]
    Recovery(String),

    #[error("Unbekanntes Muster: {0}")]
    UnknownPattern(String),

    #[error("E/A-Fehler: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DiskTestError>;
