use std::fs;
use std::path::{Path, PathBuf};

use crate::disk_info::get_disk_space;
use crate::error::{DiskTestError, Result};

/// Maximale einzelne Dateigröße: 10 TiB.
pub const MAX_FILE_SIZE_BYTES: u64 = 10 * 1024 * 1024 * 1024 * 1024;
/// Maximale Gesamt-Testgröße: 1 PiB.
pub const MAX_TOTAL_SIZE_BYTES: u64 = 1024 * 1024 * 1024 * 1024 * 1024;
/// Maximale Anzahl Testdateien (6-stellig: `disktest_999999.dat`).
pub const MAX_FILE_COUNT: usize = 999_999;

pub const FILE_PREFIX: &str = "disktest_";
pub const FILE_SUFFIX: &str = ".dat";

/// Verwaltet Testdateien (`disktest_001.dat`, `disktest_0001.dat`, ... mit dynamischer Stellenzahl).
#[derive(Debug, Clone)]
pub struct FileManager {
    target_path: PathBuf,
    file_size_bytes: u64,
    digits: usize,
}

impl FileManager {
    /// Erstellt einen neuen `FileManager` mit Validierung von Pfad und Dateigröße.
    pub fn new(
        target_path: impl Into<PathBuf>,
        file_size_bytes: u64,
        file_count_hint: Option<usize>,
    ) -> Result<Self> {
        let target_path = target_path.into();

        if file_size_bytes == 0 {
            return Err(DiskTestError::InvalidConfig(
                "Dateigröße muss größer als 0 sein.".to_string(),
            ));
        }
        if file_size_bytes > MAX_FILE_SIZE_BYTES {
            return Err(DiskTestError::InvalidConfig(format!(
                "Dateigröße zu groß (max 10 TB): {file_size_bytes} Bytes"
            )));
        }
        if !target_path.exists() {
            return Err(DiskTestError::InvalidPath(target_path));
        }
        if !target_path.is_dir() {
            return Err(DiskTestError::NotADirectory(target_path));
        }

        let digits = file_count_hint
            .map(Self::calculate_digits)
            .unwrap_or(3);

        Ok(Self {
            target_path,
            file_size_bytes,
            digits,
        })
    }

    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    pub fn file_size_bytes(&self) -> u64 {
        self.file_size_bytes
    }

    pub fn digits(&self) -> usize {
        self.digits
    }

    /// Berechnet die benötigte Stellenzahl (3..=6).
    pub fn calculate_digits(file_count: usize) -> usize {
        if file_count < 1_000 {
            3
        } else if file_count < 10_000 {
            4
        } else if file_count < 100_000 {
            5
        } else {
            6
        }
    }

    /// Berechnet die Anzahl benötigter Testdateien für `total_size_bytes` (mind. 1, max 999.999).
    pub fn calculate_file_count(&self, total_size_bytes: u64) -> Result<usize> {
        if total_size_bytes == 0 {
            return Err(DiskTestError::InvalidConfig(
                "Gesamtgröße muss größer als 0 sein.".to_string(),
            ));
        }
        if total_size_bytes > MAX_TOTAL_SIZE_BYTES {
            return Err(DiskTestError::InvalidConfig(format!(
                "Gesamtgröße zu groß (max 1 PB): {total_size_bytes} Bytes"
            )));
        }

        let raw_count = (total_size_bytes / self.file_size_bytes).max(1);
        if raw_count > MAX_FILE_COUNT as u64 {
            return Err(DiskTestError::TooManyFiles {
                count: raw_count as usize,
                max: MAX_FILE_COUNT,
            });
        }
        Ok(raw_count as usize)
    }

    /// Generiert den Dateipfad für einen 0-basierten Engine-Index (`0` -> `disktest_001.dat`).
    pub fn get_file_path(&self, index: usize) -> Result<PathBuf> {
        let max_count = 10_usize.pow(self.digits as u32) - 1;
        if index >= max_count {
            return Err(DiskTestError::InvalidFileIndex(format!(
                "Index {index} zu groß für {}-stellige Dateinamen (max {}).",
                self.digits,
                max_count - 1
            )));
        }
        let filename = format!("{FILE_PREFIX}{:0width$}{FILE_SUFFIX}", index + 1, width = self.digits);
        Ok(self.target_path.join(filename))
    }

    /// Extrahiert den 1-basierten Dateiindex (`1..=999999`) aus einem Dateinamen.
    pub fn extract_file_index(filename: &str) -> Option<usize> {
        let middle = filename.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
        if middle.is_empty() || !middle.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let index: usize = middle.parse().ok()?;
        if (1..=MAX_FILE_COUNT).contains(&index) {
            Some(index)
        } else {
            None
        }
    }

    /// Findet alle vorhandenen `disktest_*.dat`-Dateien, sortiert nach numerischem Index.
    pub fn find_existing_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<(usize, PathBuf)> = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.target_path) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if let Some(idx) = Self::extract_file_index(name) {
                            files.push((idx, path));
                        }
                    }
                }
            }
        }
        files.sort_by_key(|(idx, _)| *idx);
        files.into_iter().map(|(_, p)| p).collect()
    }

    /// Prüft ob Testdateien im Zielpfad existieren.
    pub fn files_exist(&self) -> bool {
        !self.find_existing_files().is_empty()
    }

    /// Zählt existierende Testdateien.
    pub fn count_existing_files(&self) -> usize {
        self.find_existing_files().len()
    }

    /// Berechnet die Gesamtgröße existierender Testdateien in Bytes.
    pub fn get_existing_files_size(&self) -> u64 {
        self.find_existing_files()
            .into_iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
            .sum()
    }

    /// Löscht alle Testdateien im Zielpfad. Gibt `(gelöscht, fehler)` zurück.
    pub fn delete_test_files(&self) -> (usize, usize) {
        let mut deleted = 0;
        let mut errors = 0;
        for path in self.find_existing_files() {
            match fs::remove_file(&path) {
                Ok(()) => deleted += 1,
                Err(_) => errors += 1,
            }
        }
        (deleted, errors)
    }

    /// Ermittelt freien Speicherplatz im Zielpfad in Bytes.
    pub fn get_free_space(&self) -> Result<u64> {
        Ok(get_disk_space(&self.target_path)?.free_bytes)
    }

    /// Ermittelt gesamten Speicherplatz im Zielpfad in Bytes.
    pub fn get_total_space(&self) -> Result<u64> {
        Ok(get_disk_space(&self.target_path)?.total_bytes)
    }

    /// Migriert vorhandene Dateien auf die aktuelle Stellenzahl (`self.digits`).
    /// Gibt `(umbenannt, fehler)` zurück.
    pub fn migrate_old_filenames(&self) -> (usize, usize) {
        let existing = self.find_existing_files();
        if existing.is_empty() {
            return (0, 0);
        }

        let mut renamed = 0;
        let mut errors = 0;

        for old_path in existing {
            let Some(old_name) = old_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(middle) = old_name
                .strip_prefix(FILE_PREFIX)
                .and_then(|s| s.strip_suffix(FILE_SUFFIX))
            else {
                continue;
            };
            if !middle.bytes().all(|b| b.is_ascii_digit()) || middle.len() == self.digits {
                continue;
            }
            let Ok(file_number) = middle.parse::<usize>() else {
                continue;
            };

            let new_name = format!(
                "{FILE_PREFIX}{file_number:0width$}{FILE_SUFFIX}",
                width = self.digits
            );
            let new_path = self.target_path.join(new_name);
            if new_path.exists() {
                errors += 1;
                continue;
            }
            match fs::rename(&old_path, &new_path) {
                Ok(()) => renamed += 1,
                Err(_) => errors += 1,
            }
        }

        (renamed, errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dynamic_digits_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let fm3 = FileManager::new(dir.path(), 1024 * 1024, Some(500)).unwrap();
        assert_eq!(fm3.digits(), 3);
        assert_eq!(
            fm3.get_file_path(0).unwrap().file_name().unwrap(),
            "disktest_001.dat"
        );

        let fm4 = FileManager::new(dir.path(), 1024 * 1024, Some(1500)).unwrap();
        assert_eq!(fm4.digits(), 4);
        assert_eq!(
            fm4.get_file_path(41).unwrap().file_name().unwrap(),
            "disktest_0042.dat"
        );

        assert_eq!(FileManager::calculate_digits(999), 3);
        assert_eq!(FileManager::calculate_digits(1000), 4);
        assert_eq!(FileManager::calculate_digits(10_000), 5);
        assert_eq!(FileManager::calculate_digits(100_000), 6);
    }

    #[test]
    fn test_extract_index_and_migrate_and_delete() {
        assert_eq!(FileManager::extract_file_index("disktest_001.dat"), Some(1));
        assert_eq!(FileManager::extract_file_index("disktest_00042.dat"), Some(42));
        assert_eq!(FileManager::extract_file_index("disktest_000.dat"), None);
        assert_eq!(FileManager::extract_file_index("other_001.dat"), None);

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("disktest_001.dat"), vec![0u8; 100]).unwrap();
        fs::write(dir.path().join("disktest_002.dat"), vec![0u8; 200]).unwrap();

        let fm4 = FileManager::new(dir.path(), 1024 * 1024, Some(2000)).unwrap();
        assert_eq!(fm4.get_existing_files_size(), 300);

        let (renamed, errors) = fm4.migrate_old_filenames();
        assert_eq!(renamed, 2);
        assert_eq!(errors, 0);
        assert!(dir.path().join("disktest_0001.dat").exists());
        assert!(dir.path().join("disktest_0002.dat").exists());

        let (deleted, del_errors) = fm4.delete_test_files();
        assert_eq!(deleted, 2);
        assert_eq!(del_errors, 0);
        assert!(!fm4.files_exist());
    }

    #[test]
    fn test_validation_rejects_invalid_inputs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(FileManager::new(dir.path(), 0, None).is_err());
        assert!(FileManager::new(dir.path().join("missing"), 1024, None).is_err());
        let fm = FileManager::new(dir.path(), 1, None).unwrap();
        assert!(fm.calculate_file_count(0).is_err());
        assert!(fm.calculate_file_count(2_000_000).is_err());
    }

    #[test]
    fn test_migrate_does_not_overwrite_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("disktest_001.dat"), b"old").unwrap();
        fs::write(dir.path().join("disktest_0001.dat"), b"existing").unwrap();

        let fm4 = FileManager::new(dir.path(), 1024 * 1024, Some(2000)).unwrap();
        let (renamed, errors) = fm4.migrate_old_filenames();
        assert_eq!(renamed, 0);
        assert_eq!(errors, 1);
        assert_eq!(fs::read(dir.path().join("disktest_0001.dat")).unwrap(), b"existing");
        assert_eq!(fs::read(dir.path().join("disktest_001.dat")).unwrap(), b"old");
    }
}
