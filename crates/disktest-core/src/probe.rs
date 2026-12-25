use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rand::{Rng, RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::disk_info::get_disk_space;
use crate::error::{DiskTestError, Result};
use crate::platform::{
    flush_file_cache, get_sector_size, open_read_direct_or_buffered, open_write_direct_or_buffered,
    AlignedBuffer,
};

pub const PROBE_PREFIX: &str = "disktest_probe_";
pub const PROBE_SUFFIX: &str = ".dat";
const PROBE_MAGIC: &[u8; 8] = b"DKTPROBE";
const HEADER_LEN: usize = 32;
const DEFAULT_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Standard-Probe-Größe, falls nicht explizit angegeben (1 GiB).
pub const DEFAULT_PROBE_SIZE_BYTES: u64 = 1024 * 1024 * 1024;

/// Konfiguration für den Fake-Kapazitäts-Schnelltest (analog zu `f3probe`).
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    pub target_path: PathBuf,
    /// Zu schreibende Gesamtgröße in Bytes (`None` = freier Speicher, max. `DEFAULT_PROBE_SIZE_BYTES`).
    pub probe_size_bytes: Option<u64>,
    /// Blockgröße pro Probe-Einheit (mind. 4096 Bytes, Vielfaches der Sektorgröße empfohlen).
    pub block_size_bytes: usize,
    /// Probe-Dateien nach dem Test automatisch wieder löschen.
    pub cleanup: bool,
    pub use_direct_io: bool,
}

impl ProbeConfig {
    pub fn new(target_path: impl Into<PathBuf>) -> Self {
        Self {
            target_path: target_path.into(),
            probe_size_bytes: None,
            block_size_bytes: 1024 * 1024,
            cleanup: true,
            use_direct_io: true,
        }
    }
}

/// Fortschrittsmeldung während eines Probe-Laufs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeProgress {
    pub phase: String,
    pub blocks_done: usize,
    pub total_blocks: usize,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub speed_mbps: f64,
}

/// Ergebnis des Fake-Kapazitäts-Schnelltests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub blocks_written: usize,
    pub blocks_verified: usize,
    pub ok_blocks: usize,
    pub zeroed_blocks: usize,
    pub wrapped_blocks: usize,
    pub corrupted_blocks: usize,
    pub bytes_tested: u64,
    pub estimated_real_bytes: Option<u64>,
    pub suspected_fake: bool,
    pub cancelled: bool,
    pub elapsed_seconds: f64,
    pub details: Vec<String>,
}

fn fill_probe_block(buf: &mut [u8], seed: u64, block_idx: u64, byte_offset: u64) {
    buf[0..8].copy_from_slice(PROBE_MAGIC);
    buf[8..16].copy_from_slice(&seed.to_le_bytes());
    buf[16..24].copy_from_slice(&block_idx.to_le_bytes());
    buf[24..32].copy_from_slice(&byte_offset.to_le_bytes());

    let block_seed = seed ^ block_idx.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut rng = ChaCha8Rng::seed_from_u64(block_seed);
    rng.fill_bytes(&mut buf[HEADER_LEN..]);
}

#[derive(Debug, PartialEq, Eq)]
enum BlockCheck {
    Ok,
    Zeroed,
    Wrapped { found_block_idx: u64 },
    Corrupted,
}

fn verify_probe_block(actual: &[u8], expected: &[u8], seed: u64, expected_idx: u64) -> BlockCheck {
    if actual == expected {
        return BlockCheck::Ok;
    }
    if actual.iter().all(|&b| b == 0) {
        return BlockCheck::Zeroed;
    }
    if actual.len() >= HEADER_LEN && &actual[0..8] == PROBE_MAGIC {
        let found_seed = u64::from_le_bytes(actual[8..16].try_into().unwrap());
        let found_idx = u64::from_le_bytes(actual[16..24].try_into().unwrap());
        if found_seed == seed && found_idx != expected_idx {
            return BlockCheck::Wrapped {
                found_block_idx: found_idx,
            };
        }
    }
    BlockCheck::Corrupted
}

fn segment_path(target: &Path, seg_idx: usize) -> PathBuf {
    target.join(format!("{PROBE_PREFIX}{:03}{PROBE_SUFFIX}", seg_idx + 1))
}

fn cleanup_probe_files(paths: &[PathBuf]) {
    for p in paths {
        let _ = fs::remove_file(p);
    }
}

/// Führt den schnellen Fake-Kapazitäts-Test durch.
pub fn run_fake_capacity_probe<F>(
    config: &ProbeConfig,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ProbeResult>
where
    F: FnMut(ProbeProgress),
{
    if !config.target_path.exists() || !config.target_path.is_dir() {
        return Err(DiskTestError::InvalidPath(config.target_path.clone()));
    }
    if config.block_size_bytes < 4096 {
        return Err(DiskTestError::InvalidConfig(
            "Probe-Blockgröße muss mindestens 4096 Bytes sein.".to_string(),
        ));
    }

    let start = Instant::now();
    let space = get_disk_space(&config.target_path)?;
    let block_size = config.block_size_bytes;
    let block_u64 = block_size as u64;

    let desired_bytes = config
        .probe_size_bytes
        .unwrap_or_else(|| space.free_bytes.min(DEFAULT_PROBE_SIZE_BYTES));
    if desired_bytes > space.free_bytes {
        return Err(DiskTestError::InsufficientSpace {
            requested: crate::disk_info::format_bytes(desired_bytes),
            available: crate::disk_info::format_bytes(space.free_bytes),
        });
    }

    let total_blocks = (desired_bytes / block_u64) as usize;
    if total_blocks == 0 {
        return Err(DiskTestError::InvalidConfig(
            "Probe-Größe ist kleiner als ein einzelner Block.".to_string(),
        ));
    }
    let total_bytes = total_blocks as u64 * block_u64;

    let blocks_per_segment = (DEFAULT_SEGMENT_BYTES / block_u64).max(1) as usize;
    let sector_size = get_sector_size(&config.target_path) as usize;
    let align = sector_size.max(4096);
    let mut write_buf = AlignedBuffer::new(block_size, align)?;
    let mut read_buf = AlignedBuffer::new(block_size, align)?;
    let seed: u64 = rand::thread_rng().gen();

    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut blocks_written = 0usize;
    let mut cancelled = false;

    // Phase 1: Schreiben
    let write_start = Instant::now();
    let mut block_idx = 0usize;
    let mut seg_idx = 0usize;
    while block_idx < total_blocks {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let path = segment_path(&config.target_path, seg_idx);
        let seg_blocks = (total_blocks - block_idx).min(blocks_per_segment);
        let (mut file, _direct) =
            open_write_direct_or_buffered(&path, config.use_direct_io, true, block_size, 0)?;
        created_files.push(path);

        for _ in 0..seg_blocks {
            if cancel.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let offset = block_idx as u64 * block_u64;
            fill_probe_block(&mut write_buf, seed, block_idx as u64, offset);
            file.write_all(&write_buf)?;
            block_idx += 1;
            blocks_written += 1;

            let done_bytes = blocks_written as u64 * block_u64;
            let elapsed = write_start.elapsed().as_secs_f64();
            let speed_mbps = if elapsed > 0.0 {
                (done_bytes as f64 / (1024.0 * 1024.0)) / elapsed
            } else {
                0.0
            };
            on_progress(ProbeProgress {
                phase: "Schreiben".to_string(),
                blocks_done: blocks_written,
                total_blocks,
                bytes_done: done_bytes,
                total_bytes,
                speed_mbps,
            });
        }
        file.sync_all()?;
        seg_idx += 1;
    }

    // Phase 2: Verifizieren
    let mut ok_blocks = 0usize;
    let mut zeroed_blocks = 0usize;
    let mut wrapped_blocks = 0usize;
    let mut corrupted_blocks = 0usize;
    let mut blocks_verified = 0usize;
    let mut first_bad_offset: Option<u64> = None;
    let mut details: Vec<String> = Vec::new();

    if !cancelled {
        let verify_start = Instant::now();
        let mut verify_idx = 0usize;
        for path in &created_files {
            if cancel.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let file_len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let seg_blocks = (file_len / block_u64) as usize;
            let used_direct_guess = config.use_direct_io && (block_size as u64).is_multiple_of(sector_size as u64);
            flush_file_cache(path, used_direct_guess);

            let (mut file, _) =
                open_read_direct_or_buffered(path, config.use_direct_io, block_size, 0)?;

            for _ in 0..seg_blocks {
                if cancel.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                let offset = verify_idx as u64 * block_u64;
                fill_probe_block(&mut write_buf, seed, verify_idx as u64, offset);
                match file.read_exact(&mut read_buf) {
                    Ok(()) => match verify_probe_block(&read_buf, &write_buf, seed, verify_idx as u64)
                    {
                        BlockCheck::Ok => ok_blocks += 1,
                        BlockCheck::Zeroed => {
                            zeroed_blocks += 1;
                            if first_bad_offset.is_none() {
                                first_bad_offset = Some(offset);
                            }
                            if details.len() < 10 {
                                details.push(format!(
                                    "Block {verify_idx}: nur Nullen gelesen (mögliche Fake-Null-Seite)"
                                ));
                            }
                        }
                        BlockCheck::Wrapped { found_block_idx } => {
                            wrapped_blocks += 1;
                            if first_bad_offset.is_none() {
                                first_bad_offset = Some(offset);
                            }
                            if details.len() < 10 {
                                details.push(format!(
                                    "Block {verify_idx}: Wrap-Around erkannt (enthält Block {found_block_idx})!"
                                ));
                            }
                        }
                        BlockCheck::Corrupted => {
                            corrupted_blocks += 1;
                            if first_bad_offset.is_none() {
                                first_bad_offset = Some(offset);
                            }
                            if details.len() < 10 {
                                details.push(format!("Block {verify_idx}: Daten beschädigt"));
                            }
                        }
                    },
                    Err(e) => {
                        corrupted_blocks += 1;
                        if first_bad_offset.is_none() {
                            first_bad_offset = Some(offset);
                        }
                        if details.len() < 10 {
                            details.push(format!("Block {verify_idx}: Lesefehler ({e})"));
                        }
                    }
                }
                verify_idx += 1;
                blocks_verified += 1;

                let done_bytes = blocks_verified as u64 * block_u64;
                let elapsed = verify_start.elapsed().as_secs_f64();
                let speed_mbps = if elapsed > 0.0 {
                    (done_bytes as f64 / (1024.0 * 1024.0)) / elapsed
                } else {
                    0.0
                };
                on_progress(ProbeProgress {
                    phase: "Verifizieren".to_string(),
                    blocks_done: blocks_verified,
                    total_blocks: blocks_written,
                    bytes_done: done_bytes,
                    total_bytes: blocks_written as u64 * block_u64,
                    speed_mbps,
                });
            }
        }
    }

    if config.cleanup {
        cleanup_probe_files(&created_files);
    }

    let suspected_fake = wrapped_blocks > 0 || zeroed_blocks > 0;
    let estimated_real_bytes = if suspected_fake {
        first_bad_offset
    } else {
        None
    };

    Ok(ProbeResult {
        blocks_written,
        blocks_verified,
        ok_blocks,
        zeroed_blocks,
        wrapped_blocks,
        corrupted_blocks,
        bytes_tested: blocks_verified as u64 * block_u64,
        estimated_real_bytes,
        suspected_fake,
        cancelled,
        elapsed_seconds: start.elapsed().as_secs_f64(),
        details,
    })
}

/// Hilfsfunktion zum manuellen Bereinigen verbliebener `disktest_probe_*.dat`-Dateien.
pub fn delete_probe_files(target_path: &Path) -> usize {
    let mut deleted = 0;
    if let Ok(entries) = fs::read_dir(target_path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with(PROBE_PREFIX)
                        && name.ends_with(PROBE_SUFFIX)
                        && fs::remove_file(&p).is_ok()
                    {
                        deleted += 1;
                    }
                }
            }
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_probe_healthy_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ProbeConfig {
            target_path: dir.path().to_path_buf(),
            probe_size_bytes: Some(256 * 1024),
            block_size_bytes: 64 * 1024,
            cleanup: true,
            use_direct_io: false,
        };
        let cancel = AtomicBool::new(false);
        let res = run_fake_capacity_probe(&cfg, &cancel, |_| {}).unwrap();
        assert_eq!(res.blocks_written, 4);
        assert_eq!(res.ok_blocks, 4);
        assert_eq!(res.wrapped_blocks, 0);
        assert_eq!(res.zeroed_blocks, 0);
        assert!(!res.suspected_fake);
        assert!(!dir.path().join("disktest_probe_001.dat").exists());
    }

    #[test]
    fn test_verify_probe_block_detects_wrap_and_zero() {
        let seed = 77_u64;
        let mut expected0 = vec![0u8; 4096];
        fill_probe_block(&mut expected0, seed, 0, 0);

        let mut block5 = vec![0u8; 4096];
        fill_probe_block(&mut block5, seed, 5, 5 * 4096);

        assert_eq!(verify_probe_block(&expected0, &expected0, seed, 0), BlockCheck::Ok);
        assert_eq!(
            verify_probe_block(&block5, &expected0, seed, 0),
            BlockCheck::Wrapped { found_block_idx: 5 }
        );
        assert_eq!(
            verify_probe_block(&vec![0u8; 4096], &expected0, seed, 0),
            BlockCheck::Zeroed
        );

        let mut corrupted = expected0.clone();
        corrupted[100] ^= 0xFF;
        assert_eq!(
            verify_probe_block(&corrupted, &expected0, seed, 0),
            BlockCheck::Corrupted
        );
    }

    #[test]
    fn test_probe_respects_cancel_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ProbeConfig {
            target_path: dir.path().to_path_buf(),
            probe_size_bytes: Some(256 * 1024),
            block_size_bytes: 64 * 1024,
            cleanup: true,
            use_direct_io: false,
        };
        let cancel = AtomicBool::new(true);
        let res = run_fake_capacity_probe(&cfg, &cancel, |_| {}).unwrap();
        assert!(res.cancelled);
        assert!(!dir.path().join("disktest_probe_001.dat").exists());
    }
}
