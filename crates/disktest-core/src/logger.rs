use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Log-Level für Datei- und GUI-Logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Success => "SUCCESS",
            LogLevel::Warning => "WARNING",
            LogLevel::Error => "ERROR",
        }
    }
}

/// Einzelner Log-Eintrag für Events und GUI-Anzeige.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
}

impl LogEntry {
    pub fn new(level: LogLevel, message: impl Into<String>) -> Self {
        Self {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            level,
            message: message.into(),
        }
    }

    pub fn format_line(&self) -> String {
        format!(
            "[{}] {:<7} {}",
            self.timestamp,
            self.level.as_str(),
            self.message
        )
    }
}

/// Datei-Logger (`disktest_YYYYMMDD_HHMMSS.log`).
pub struct DiskTestLogger {
    log_path: PathBuf,
    file: Option<File>,
}

impl DiskTestLogger {
    /// Erstellt einen neuen Logger im angegebenen Verzeichnis.
    pub fn new(log_dir: &Path) -> Result<Self> {
        fs::create_dir_all(log_dir)?;
        let timestamp = Local::now().format("%Y%m%d_%H%M%S");
        let filename = format!("disktest_{timestamp}.log");
        let log_path = log_dir.join(filename);

        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)?;

        let header = format!(
            "{}\nDiskTest - Log gestartet: {}\n{}\n\n",
            "=".repeat(80),
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            "=".repeat(80)
        );
        let _ = file.write_all(header.as_bytes());
        let _ = file.flush();

        Ok(Self {
            log_path,
            file: Some(file),
        })
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn log(&mut self, level: LogLevel, message: impl Into<String>) -> LogEntry {
        let entry = LogEntry::new(level, message);
        self.write_raw(&entry.format_line());
        entry
    }

    pub fn info(&mut self, message: impl Into<String>) -> LogEntry {
        self.log(LogLevel::Info, message)
    }

    pub fn success(&mut self, message: impl Into<String>) -> LogEntry {
        self.log(LogLevel::Success, message)
    }

    pub fn warning(&mut self, message: impl Into<String>) -> LogEntry {
        self.log(LogLevel::Warning, message)
    }

    pub fn error(&mut self, message: impl Into<String>) -> LogEntry {
        self.log(LogLevel::Error, message)
    }

    pub fn separator(&mut self) {
        self.write_raw(&"-".repeat(80));
    }

    pub fn section(&mut self, title: &str) {
        self.write_raw("");
        self.write_raw(&"=".repeat(80));
        self.write_raw(&format!("  {title}"));
        self.write_raw(&"=".repeat(80));
    }

    fn write_raw(&mut self, line: &str) {
        if let Some(file) = self.file.as_mut() {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_logger_writes_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = DiskTestLogger::new(dir.path()).unwrap();
        logger.section("Test");
        logger.info("Info-Text");
        logger.success("Erfolg");
        logger.warning("Warnung");
        logger.error("Fehler");
        logger.separator();

        let content = fs::read_to_string(logger.log_path()).unwrap();
        assert!(content.contains("DiskTest - Log gestartet"));
        assert!(content.contains("INFO    Info-Text"));
        assert!(content.contains("SUCCESS Erfolg"));
        assert!(content.contains("WARNING Warnung"));
        assert!(content.contains("ERROR   Fehler"));
    }
}
