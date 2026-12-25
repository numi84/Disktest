use std::fs;
use std::path::{Path, PathBuf};

use directories::UserDirs;
use serde::{Deserialize, Serialize};

use crate::error::{DiskTestError, Result};
use crate::profiles::{recommend_profile, DeviceProfile};

/// Maximale Dateigröße unter FAT32 (4 GiB - 1 Byte).
pub const FAT32_MAX_FILE_SIZE_BYTES: u64 = 4 * 1024 * 1024 * 1024 - 1;
/// Empfohlene maximale Dateigröße unter FAT32 (2 GiB für saubere Chunks).
pub const FAT32_RECOMMENDED_MAX_FILE_SIZE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Bus-Typ eines Laufwerks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusType {
    Nvme,
    Sata,
    Usb,
    Sas,
    Scsi,
    Ata,
    SdMmc,
    Virtual,
    #[default]
    Unknown,
}

impl BusType {
    pub fn display_name(self) -> &'static str {
        match self {
            BusType::Nvme => "NVMe",
            BusType::Sata => "SATA",
            BusType::Usb => "USB",
            BusType::Sas => "SAS",
            BusType::Scsi => "SCSI",
            BusType::Ata => "ATA",
            BusType::SdMmc => "SD/MMC",
            BusType::Virtual => "Virtual",
            BusType::Unknown => "Unbekannt",
        }
    }
}

/// Medientyp eines Laufwerks (SSD vs. HDD).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaType {
    Ssd,
    Hdd,
    #[default]
    Unknown,
}

impl MediaType {
    pub fn display_name(self) -> &'static str {
        match self {
            MediaType::Ssd => "SSD",
            MediaType::Hdd => "HDD",
            MediaType::Unknown => "Unbekannt",
        }
    }
}

/// Dateisystem- und Hardware-Eigenschaften eines Ziel-Volumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub filesystem: Option<String>,
    pub bus_type: BusType,
    pub media_type: MediaType,
    pub max_file_size_bytes: Option<u64>,
}

impl VolumeInfo {
    pub fn unknown() -> Self {
        Self {
            filesystem: None,
            bus_type: BusType::Unknown,
            media_type: MediaType::Unknown,
            max_file_size_bytes: None,
        }
    }

    pub fn is_fat32(&self) -> bool {
        self.filesystem
            .as_deref()
            .is_some_and(|fs| fs.eq_ignore_ascii_case("FAT32"))
    }

    pub fn recommended_profile(&self) -> DeviceProfile {
        recommend_profile(self)
    }

    /// Kompaktes Badge für GUI/CLI (z. B. `"NTFS | NVMe | SSD"`).
    pub fn short_badge(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ref fs) = self.filesystem {
            parts.push(fs.clone());
        }
        if self.bus_type != BusType::Unknown {
            parts.push(self.bus_type.display_name().to_string());
        }
        if self.media_type != MediaType::Unknown {
            parts.push(self.media_type.display_name().to_string());
        }
        if parts.is_empty() {
            "Unbekannt".to_string()
        } else {
            parts.join(" | ")
        }
    }
}

/// Ermittelt Dateisystem, Bus-Typ und Medientyp eines Laufwerks (sauberer Fallback bei POSIX/Fehlern).
pub fn get_volume_info(path: &Path) -> VolumeInfo {
    if !path.exists() {
        return VolumeInfo::unknown();
    }
    crate::platform::get_volume_info(path)
}

/// Speicherplatz-Informationen eines Laufwerks oder Verzeichnisses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpace {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

/// Zusammenfassung eines Laufwerks/Pfads für CLI und GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfoSummary {
    pub path: String,
    pub exists: bool,
    pub writable: bool,
    pub drive_letter: Option<char>,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub total_formatted: String,
    pub free_formatted: String,
    pub used_formatted: String,
    pub filesystem: Option<String>,
    pub bus_type: BusType,
    pub media_type: MediaType,
    pub recommended_profile: DeviceProfile,
    pub max_file_size_bytes: Option<u64>,
}

/// Ermittelt Speicherplatzinformationen für `path`.
pub fn get_disk_space(path: &Path) -> Result<DiskSpace> {
    if !path.exists() {
        return Err(DiskTestError::InvalidPath(path.to_path_buf()));
    }

    get_disk_space_impl(path)
}

#[cfg(windows)]
fn get_disk_space_impl(path: &Path) -> Result<DiskSpace> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut free_bytes_available: u64 = 0;
    let mut total_number_of_bytes: u64 = 0;
    let mut total_number_of_free_bytes: u64 = 0;

    // SAFETY: `wide` ist null-terminiert und alle Pointer zeigen auf gültige Variablen.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_available,
            &mut total_number_of_bytes,
            &mut total_number_of_free_bytes,
        )
    };

    if ok == 0 {
        return Err(DiskTestError::Io(std::io::Error::last_os_error()));
    }

    let used_bytes = total_number_of_bytes.saturating_sub(free_bytes_available);
    Ok(DiskSpace {
        total_bytes: total_number_of_bytes,
        free_bytes: free_bytes_available,
        used_bytes,
    })
}

#[cfg(unix)]
fn get_disk_space_impl(path: &Path) -> Result<DiskSpace> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| DiskTestError::InvalidPath(path.to_path_buf()))?;

    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if ret != 0 {
        return Err(DiskTestError::Io(std::io::Error::last_os_error()));
    }

    let frsize = stat.f_frsize as u64;
    let total_bytes = (stat.f_blocks as u64).saturating_mul(frsize);
    let free_bytes = (stat.f_bavail as u64).saturating_mul(frsize);
    let used_bytes = total_bytes.saturating_sub(free_bytes);

    Ok(DiskSpace {
        total_bytes,
        free_bytes,
        used_bytes,
    })
}

#[cfg(not(any(windows, unix)))]
fn get_disk_space_impl(_path: &Path) -> Result<DiskSpace> {
    Ok(DiskSpace {
        total_bytes: 0,
        free_bytes: 0,
        used_bytes: 0,
    })
}

/// Listet alle zugreifbaren Laufwerke auf.
///
/// Unter Windows wird `GetLogicalDrives()` verwendet und jedes Laufwerk über
/// `GetDiskFreeSpaceExW` geprüft, ohne leere optische Laufwerke zu blockieren.
pub fn list_available_drives() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let mask = unsafe { GetLogicalDrives() };
        let mut drives = Vec::new();
        for i in 0..26_u32 {
            if (mask & (1 << i)) != 0 {
                let letter = (b'A' + i as u8) as char;
                let path = PathBuf::from(format!("{letter}:\\"));
                if get_disk_space_impl(&path).is_ok() {
                    drives.push(path);
                }
            }
        }
        drives
    }
    #[cfg(unix)]
    {
        let mut drives = vec![PathBuf::from("/")];
        for base in ["/mnt", "/media", "/Volumes"] {
            let p = Path::new(base);
            if let Ok(entries) = fs::read_dir(p) {
                for entry in entries.flatten() {
                    if let Ok(ft) = entry.file_type() {
                        if ft.is_dir() {
                            drives.push(entry.path());
                        }
                    }
                }
            }
        }
        drives
    }
    #[cfg(not(any(windows, unix)))]
    {
        Vec::new()
    }
}

/// Extrahiert den Laufwerksbuchstaben unter Windows (z.B. `'D'`).
pub fn get_drive_letter(path: &Path) -> Option<char> {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

/// Prüft ob ein Pfad existiert und ein Verzeichnis ist.
pub fn is_valid_path(path: &Path) -> bool {
    path.exists() && path.is_dir()
}

/// Prüft ob ein Verzeichnis beschreibbar ist (erstellt und löscht `.disktest_write_test`).
pub fn is_writable(path: &Path) -> bool {
    if !is_valid_path(path) {
        return false;
    }
    let test_file = path.join(".disktest_write_test");
    match fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&test_file)
    {
        Ok(_) => {
            let _ = fs::remove_file(&test_file);
            true
        }
        Err(_) => false,
    }
}

/// Formatiert Bytes in lesbares Binär-Format (B, KB, MB, GB, TB, PB).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit_idx = 0;
    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }
    if (value - value.trunc()).abs() < f64::EPSILON {
        format!("{} {}", value as u64, UNITS[unit_idx])
    } else {
        format!("{value:.1} {}", UNITS[unit_idx])
    }
}

/// Formatiert Bytes pro Sekunde (z.B. `"185.3 MB/s"`).
pub fn format_bytes_per_second(bytes_per_sec: f64) -> String {
    const UNITS: [&str; 5] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s"];
    if bytes_per_sec <= 0.0 || !bytes_per_sec.is_finite() {
        return "0.0 B/s".to_string();
    }
    let mut value = bytes_per_sec;
    let mut unit_idx = 0;
    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }
    format!("{value:.1} {}", UNITS[unit_idx])
}

/// Formatiert Geschwindigkeit in MB/s (oder GB/s ab 1024 MB/s).
pub fn format_speed_mbps(mbps: f64) -> String {
    if mbps <= 0.0 || !mbps.is_finite() {
        return "0.0 MB/s".to_string();
    }
    if mbps >= 1024.0 {
        format!("{:.2} GB/s", mbps / 1024.0)
    } else {
        format!("{mbps:.1} MB/s")
    }
}

/// Formatiert eine Dauer in Sekunden (z.B. `"2h 15m 4s"`, `"5m 12s"`, `"42s"`).
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m}m {s}s")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// Erstellt eine vollständige Zusammenfassung für einen Pfad.
pub fn get_disk_info_summary(path: &Path) -> Result<DiskInfoSummary> {
    let space = get_disk_space(path)?;
    let vol = get_volume_info(path);
    Ok(DiskInfoSummary {
        path: path.to_string_lossy().to_string(),
        exists: path.exists(),
        writable: is_writable(path),
        drive_letter: get_drive_letter(path),
        total_bytes: space.total_bytes,
        free_bytes: space.free_bytes,
        used_bytes: space.used_bytes,
        total_formatted: format_bytes(space.total_bytes),
        free_formatted: format_bytes(space.free_bytes),
        used_formatted: format_bytes(space.used_bytes),
        recommended_profile: vol.recommended_profile(),
        filesystem: vol.filesystem,
        bus_type: vol.bus_type,
        media_type: vol.media_type,
        max_file_size_bytes: vol.max_file_size_bytes,
    })
}

/// Standard-Verzeichnis für Logs im Benutzerordner (`<HOME>/DiskTest_Logs`).
pub fn default_user_log_dir() -> PathBuf {
    UserDirs::new()
        .map(|u| u.home_dir().join("DiskTest_Logs"))
        .unwrap_or_else(|| PathBuf::from("DiskTest_Logs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_formatting() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1 KB");
        assert_eq!(format_bytes(1024 * 1024), "1 MB");
        assert_eq!(format_bytes(1536 * 1024 * 1024), "1.5 GB");
        assert_eq!(format_speed_mbps(185.3), "185.3 MB/s");
        assert_eq!(format_speed_mbps(2048.0), "2.00 GB/s");
        assert_eq!(format_duration(45.0), "45s");
        assert_eq!(format_duration(90.0), "1m 30s");
        assert_eq!(format_duration(3661.0), "1h 1m 1s");
    }

    #[test]
    fn test_disk_space_and_writable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_valid_path(dir.path()));
        assert!(is_writable(dir.path()));
        let space = get_disk_space(dir.path()).unwrap();
        assert!(space.total_bytes > 0);
        assert!(space.total_bytes >= space.free_bytes);
    }
}
