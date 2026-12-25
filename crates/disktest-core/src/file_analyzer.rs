use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::error::{DiskTestError, Result};
use crate::file_manager::FileManager;
use crate::patterns::{detect_pattern_from_sample, PatternGenerator, PatternType, PATTERN_SEQUENCE};
use crate::session::{SessionData, SessionManager};

pub const SAMPLE_SIZE: usize = 1024;

/// Analyseergebnis für eine einzelne Testdatei.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAnalysisResult {
    pub filepath: PathBuf,
    /// 1-basierter Dateiindex aus dem Dateinamen (z.B. `disktest_042.dat` -> `42`).
    pub file_index: usize,
    pub detected_pattern: Option<PatternType>,
    pub is_complete: bool,
    pub actual_size: u64,
    pub expected_size: u64,
}

/// Gegenseitig ausschließende Kategorien für vorhandene Testdateien.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CategorizedFiles {
    pub complete: Vec<FileAnalysisResult>,
    pub smaller_consistent: Vec<FileAnalysisResult>,
    pub corrupted_incomplete: Vec<FileAnalysisResult>,
}

/// Analysiert vorhandene Testdateien, erkennt Muster/Lücken und unterstützt Recovery.
#[derive(Debug, Clone)]
pub struct FileAnalyzer {
    target_path: PathBuf,
    expected_size: u64,
    chunk_size: usize,
}

impl FileAnalyzer {
    /// Erstellt einen neuen `FileAnalyzer`.
    ///
    /// Berechnet `expected_size` exakt wie `TestEngine` (`(expected_file_size_bytes / chunk_size) * chunk_size`),
    /// damit es keinen 16MB-vs-32MB-Mismatch mehr gibt.
    pub fn new(
        target_path: impl Into<PathBuf>,
        expected_file_size_bytes: u64,
        chunk_size: usize,
    ) -> Result<Self> {
        let target_path = target_path.into();
        if chunk_size == 0 {
            return Err(DiskTestError::InvalidConfig(
                "Chunk-Größe muss größer als 0 sein.".to_string(),
            ));
        }
        let chunk_u64 = chunk_size as u64;
        let chunks_total = (expected_file_size_bytes / chunk_u64).max(1);
        let expected_size = chunks_total * chunk_u64;

        Ok(Self {
            target_path,
            expected_size,
            chunk_size,
        })
    }

    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    pub fn expected_size(&self) -> u64 {
        self.expected_size
    }

    pub fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    /// Analysiert alle vorhandenen `disktest_*.dat`-Dateien, sortiert nach Dateiindex.
    pub fn analyze_existing_files(&self) -> Vec<FileAnalysisResult> {
        let mut results = Vec::new();
        let Ok(entries) = fs::read_dir(&self.target_path) else {
            return results;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(file_index) = FileManager::extract_file_index(name) else {
                continue;
            };
            let actual_size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let detected_pattern = Self::detect_pattern(&path);
            results.push(FileAnalysisResult {
                filepath: path,
                file_index,
                detected_pattern,
                is_complete: actual_size == self.expected_size,
                actual_size,
                expected_size: self.expected_size,
            });
        }

        results.sort_by_key(|r| r.file_index);
        results
    }

    /// Erkennt das Bitmuster einer Datei anhand der ersten 1 KB.
    pub fn detect_pattern(filepath: &Path) -> Option<PatternType> {
        let mut file = File::open(filepath).ok()?;
        let mut sample = [0u8; SAMPLE_SIZE];
        let n = file.read(&mut sample).ok()?;
        if n == 0 {
            return None;
        }
        detect_pattern_from_sample(&sample[..n])
    }

    /// Kategorisiert Dateien in `complete`, `smaller_consistent` und `corrupted_incomplete`.
    pub fn categorize_files(&self, results: &[FileAnalysisResult]) -> CategorizedFiles {
        let mut out = CategorizedFiles::default();
        for r in results {
            if r.detected_pattern.is_none() || r.actual_size == 0 || r.actual_size > self.expected_size
            {
                out.corrupted_incomplete.push(r.clone());
            } else if r.actual_size == self.expected_size {
                out.complete.push(r.clone());
            } else {
                out.smaller_consistent.push(r.clone());
            }
        }
        out
    }

    /// Schätzt das aktuelle Muster anhand der vollständigen Dateien (häufigstes Muster).
    pub fn estimate_current_pattern(&self, results: &[FileAnalysisResult]) -> Option<(PatternType, usize)> {
        let mut counts: HashMap<PatternType, usize> = HashMap::new();
        for r in results {
            if r.is_complete {
                if let Some(p) = r.detected_pattern {
                    *counts.entry(p).or_insert(0) += 1;
                }
            }
        }
        counts.into_iter().max_by_key(|(_, c)| *c)
    }

    /// Findet Lücken (0-basierte Engine-Indizes) zwischen kleinstem und größtem vorhandenem Index.
    pub fn find_missing_indices(&self, results: &[FileAnalysisResult]) -> Vec<usize> {
        if results.is_empty() {
            return Vec::new();
        }
        let existing: BTreeSet<usize> = results.iter().map(|r| r.file_index - 1).collect();
        let Some(&min_idx) = existing.first() else {
            return Vec::new();
        };
        let Some(&max_idx) = existing.last() else {
            return Vec::new();
        };
        (min_idx..=max_idx)
            .filter(|idx| !existing.contains(idx))
            .collect()
    }

    /// Füllt Lücken in der Datei-Sequenz mit dem erkannten Muster.
    ///
    /// Behebt den Python-Bug (`session_data.file_count` war undefiniert), indem `file_count`
    /// explizit übergeben wird. Gibt `(gefüllt, fehler)` zurück.
    pub fn fill_missing_files<F>(
        &self,
        results: &[FileAnalysisResult],
        file_count: usize,
        mut on_progress: F,
    ) -> Result<(usize, usize)>
    where
        F: FnMut(usize, usize, &str),
    {
        let missing = self.find_missing_indices(results);
        if missing.is_empty() {
            return Ok((0, 0));
        }

        let Some(pattern) = results.iter().find_map(|r| r.detected_pattern) else {
            return Ok((0, 0));
        };

        let max_index = results.iter().map(|r| r.file_index).max().unwrap_or(0);
        let hint = file_count.max(max_index).max(results.len());
        let fm = FileManager::new(&self.target_path, self.expected_size, Some(hint))?;
        let mut gen = PatternGenerator::new(pattern, None);
        let mut buf = vec![0u8; self.chunk_size];
        let total_missing = missing.len();

        let mut filled = 0;
        let mut errors = 0;

        for (i, engine_idx) in missing.into_iter().enumerate() {
            let Ok(filepath) = fm.get_file_path(engine_idx) else {
                errors += 1;
                continue;
            };
            let name = filepath
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            on_progress(i + 1, total_missing, &name);

            let res = (|| -> std::io::Result<()> {
                let mut f = File::create(&filepath)?;
                let mut written = 0u64;
                while written < self.expected_size {
                    let to_write = (self.expected_size - written).min(self.chunk_size as u64) as usize;
                    gen.fill_chunk(&mut buf[..to_write]);
                    f.write_all(&buf[..to_write])?;
                    written += to_write as u64;
                }
                f.sync_all()?;
                Ok(())
            })();

            match res {
                Ok(()) => filled += 1,
                Err(_) => errors += 1,
            }
        }

        Ok((filled, errors))
    }

    /// Vergrößert eine zu kleine konsistente Datei auf `self.expected_size`.
    pub fn expand_file_to_target_size<F>(
        &self,
        filepath: &Path,
        pattern_type: PatternType,
        mut on_progress: F,
    ) -> Result<()>
    where
        F: FnMut(u64, u64),
    {
        let current_size = fs::metadata(filepath)?.len();
        if current_size >= self.expected_size {
            on_progress(current_size, self.expected_size);
            return Ok(());
        }

        let bytes_to_add = self.expected_size - current_size;
        let mut gen = PatternGenerator::new(pattern_type, None);
        let mut buf = vec![0u8; self.chunk_size];

        let mut file = OpenOptions::new().append(true).open(filepath)?;
        let mut written = 0u64;
        while written < bytes_to_add {
            let chunk_len = (bytes_to_add - written).min(self.chunk_size as u64) as usize;
            gen.fill_chunk(&mut buf[..chunk_len]);
            file.write_all(&buf[..chunk_len])?;
            written += chunk_len as u64;
            on_progress(current_size + written, self.expected_size);
        }
        file.sync_all()?;
        Ok(())
    }

    /// Rekonstruiert eine `SessionData` aus vorhandenen Testdateien und speichert sie.
    pub fn reconstruct_session(
        &self,
        results: &[FileAnalysisResult],
        requested_total_size_gb: f64,
        selected_patterns: Vec<PatternType>,
        overwrite_corrupted: bool,
    ) -> Result<SessionData> {
        let usable: Vec<&FileAnalysisResult> = results
            .iter()
            .filter(|r| r.detected_pattern.is_some() && r.actual_size > 0)
            .collect();

        let last_usable = usable
            .iter()
            .max_by_key(|r| r.file_index)
            .ok_or_else(|| DiskTestError::Recovery("Keine verwendbaren Testdateien gefunden.".to_string()))?;

        let last_usable_idx = last_usable.file_index - 1;
        let current_pattern = last_usable
            .detected_pattern
            .ok_or_else(|| DiskTestError::Recovery("Bitmuster konnte nicht erkannt werden.".to_string()))?;

        let next_file_index = if overwrite_corrupted {
            results
                .iter()
                .filter(|r| !r.is_complete && (r.file_index - 1) > last_usable_idx)
                .map(|r| r.file_index - 1)
                .min()
                .unwrap_or(last_usable_idx + 1)
        } else {
            results
                .iter()
                .filter(|r| !r.is_complete)
                .map(|r| r.file_index - 1)
                .min()
                .unwrap_or(last_usable_idx + 1)
        };

        let file_size_gb = self.expected_size as f64 / (1024.0 * 1024.0 * 1024.0);
        let target_file_count = (requested_total_size_gb / file_size_gb).floor().max(1.0) as usize;
        let max_index = results.iter().map(|r| r.file_index).max().unwrap_or(0);
        let total_file_count = results.len().max(max_index).max(target_file_count);
        let next_file_index = next_file_index.min(total_file_count);

        let selected = if selected_patterns.is_empty() {
            PATTERN_SEQUENCE.to_vec()
        } else {
            selected_patterns
        };

        let mut file_patterns = HashMap::new();
        for r in results {
            if r.is_complete {
                if let Some(p) = r.detected_pattern {
                    file_patterns.insert(r.file_index - 1, p.as_code().to_string());
                }
            }
        }

        let seed: u64 = rand::thread_rng().gen();
        let mut session = SessionData::new(
            self.target_path.to_string_lossy().to_string(),
            file_size_gb,
            requested_total_size_gb,
            total_file_count,
            selected,
            seed,
        );
        session.current_pattern_name = current_pattern.as_code().to_string();
        session.current_pattern_index = current_pattern.sequence_index();
        session.current_file_index = next_file_index;
        session.current_phase = "write".to_string();
        session.current_chunk_index = 0;
        session.file_patterns = file_patterns;

        let manager = SessionManager::new(&self.target_path);
        manager.save(&session)?;

        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_analyze_categorize_gap_fill_and_expand() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 2; // 128 KB

        // Datei 1: vollständig mit 0xFF
        fs::write(dir.path().join("disktest_001.dat"), vec![0xFFu8; file_size as usize]).unwrap();
        // Datei 2: fehlt (Lücke!)
        // Datei 3: zu klein, konsistent mit 0xFF
        fs::write(dir.path().join("disktest_003.dat"), vec![0xFFu8; chunk_size]).unwrap();
        // Datei 4: leer (beschädigt)
        fs::write(dir.path().join("disktest_004.dat"), Vec::<u8>::new()).unwrap();

        let analyzer = FileAnalyzer::new(dir.path(), file_size, chunk_size).unwrap();
        let results = analyzer.analyze_existing_files();
        assert_eq!(results.len(), 3);

        let cat = analyzer.categorize_files(&results);
        assert_eq!(cat.complete.len(), 1);
        assert_eq!(cat.smaller_consistent.len(), 1);
        assert_eq!(cat.corrupted_incomplete.len(), 1);

        // Lücke erkennen und füllen
        assert_eq!(analyzer.find_missing_indices(&results), vec![1]);
        let (filled, errors) = analyzer.fill_missing_files(&results, 4, |_, _, _| {}).unwrap();
        assert_eq!(filled, 1);
        assert_eq!(errors, 0);
        assert!(dir.path().join("disktest_002.dat").exists());
        assert_eq!(fs::metadata(dir.path().join("disktest_002.dat")).unwrap().len(), file_size);

        // Datei 3 vergrößern
        analyzer
            .expand_file_to_target_size(&cat.smaller_consistent[0].filepath, PatternType::One, |_, _| {})
            .unwrap();
        assert_eq!(fs::metadata(dir.path().join("disktest_003.dat")).unwrap().len(), file_size);

        // Session rekonstruieren
        let refreshed = analyzer.analyze_existing_files();
        let session = analyzer
            .reconstruct_session(&refreshed, 0.001, vec![PatternType::One], true)
            .unwrap();
        assert_eq!(session.current_pattern_name, "FF");
        assert!(SessionManager::new(dir.path()).exists());
    }

    #[test]
    fn test_gap_fill_and_recover_with_high_index_over_1000() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 4096;
        let file_size = chunk_size as u64;

        fs::write(dir.path().join("disktest_1000.dat"), vec![0xAAu8; chunk_size]).unwrap();
        fs::write(dir.path().join("disktest_1002.dat"), vec![0xAAu8; chunk_size]).unwrap();

        let analyzer = FileAnalyzer::new(dir.path(), file_size, chunk_size).unwrap();
        let results = analyzer.analyze_existing_files();
        assert_eq!(analyzer.find_missing_indices(&results), vec![1000]); // 0-based index for 1001

        let (filled, errors) = analyzer.fill_missing_files(&results, 2, |_, _, _| {}).unwrap();
        assert_eq!(filled, 1);
        assert_eq!(errors, 0);
        assert!(dir.path().join("disktest_1001.dat").exists());

        let refreshed = analyzer.analyze_existing_files();
        let session = analyzer
            .reconstruct_session(&refreshed, 0.0001, vec![PatternType::AltAa], true)
            .unwrap();
        assert_eq!(session.file_count, 1002);
        assert_eq!(session.current_file_index, 1002);
    }
}
