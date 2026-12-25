use std::fmt;

use serde::{Deserialize, Serialize};

use crate::disk_info::{BusType, MediaType, VolumeInfo};
use crate::patterns::{PatternType, DEFAULT_GUI_PATTERNS};

/// Vordefinierte Geräte-Profile für SSD/NVMe, HDD und USB-Laufwerke.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceProfile {
    /// Automatische Auswahl anhand von Bus-Typ & Medientyp.
    #[default]
    Auto,
    /// Moderne SSD / NVMe: 1× Random (spart ~80 % TBW, umgeht Kompression/Zero-Page).
    Ssd,
    /// Klassische Festplatte (HDD): 4 deterministische Bitmuster.
    Hdd,
    /// USB-Stick / externes Laufwerk: 1× Random gegen Fake-Kapazitäten + 8 MB Chunks.
    Usb,
}

pub const ALL_PROFILES: [DeviceProfile; 4] = [
    DeviceProfile::Auto,
    DeviceProfile::Ssd,
    DeviceProfile::Hdd,
    DeviceProfile::Usb,
];

impl DeviceProfile {
    pub fn as_code(self) -> &'static str {
        match self {
            DeviceProfile::Auto => "auto",
            DeviceProfile::Ssd => "ssd",
            DeviceProfile::Hdd => "hdd",
            DeviceProfile::Usb => "usb",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            DeviceProfile::Auto => "Auto (empfohlen)",
            DeviceProfile::Ssd => "SSD / NVMe (1× Random)",
            DeviceProfile::Hdd => "HDD (4 Muster)",
            DeviceProfile::Usb => "USB (1× Random, 8 MB)",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(DeviceProfile::Auto),
            "ssd" | "nvme" => Some(DeviceProfile::Ssd),
            "hdd" => Some(DeviceProfile::Hdd),
            "usb" => Some(DeviceProfile::Usb),
            _ => None,
        }
    }

    /// Löst `Auto` anhand der Laufwerksinformationen in ein konkretes Profil auf.
    pub fn resolve(self, volume: &VolumeInfo) -> DeviceProfile {
        match self {
            DeviceProfile::Auto => recommend_profile(volume),
            other => other,
        }
    }

    /// Gibt die empfohlene Konfiguration für dieses Profil zurück.
    pub fn preset(self, volume: &VolumeInfo) -> ProfilePreset {
        let resolved = self.resolve(volume);
        let fat32_cap = if volume.is_fat32() {
            Some(2048)
        } else {
            None
        };

        match resolved {
            DeviceProfile::Ssd | DeviceProfile::Auto => ProfilePreset {
                profile: DeviceProfile::Ssd,
                patterns: vec![PatternType::Random],
                chunk_size_bytes: 32 * 1024 * 1024,
                max_file_size_mb: fat32_cap,
                use_direct_io: true,
                io_timeout_secs: 30.0,
                description: "1× Random spart ~80 % TBW und umgeht Controller-Kompression.",
            },
            DeviceProfile::Hdd => ProfilePreset {
                profile: DeviceProfile::Hdd,
                patterns: DEFAULT_GUI_PATTERNS.to_vec(),
                chunk_size_bytes: 32 * 1024 * 1024,
                max_file_size_mb: fat32_cap,
                use_direct_io: true,
                io_timeout_secs: 30.0,
                description: "4 klassische Bitmuster (0x00, 0xFF, 0xAA, 0x55) für Magnetplatten.",
            },
            DeviceProfile::Usb => ProfilePreset {
                profile: DeviceProfile::Usb,
                patterns: vec![PatternType::Random],
                chunk_size_bytes: 8 * 1024 * 1024,
                max_file_size_mb: fat32_cap,
                use_direct_io: true,
                io_timeout_secs: 60.0,
                description: "1× Random erkennt Fake-Sticks; 8 MB Chunks für flüssige Reaktion.",
            },
        }
    }
}

impl fmt::Display for DeviceProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_code())
    }
}

/// Konkrete Voreinstellungen eines aufgelösten Geräte-Profils.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfilePreset {
    pub profile: DeviceProfile,
    pub patterns: Vec<PatternType>,
    pub chunk_size_bytes: usize,
    pub max_file_size_mb: Option<u64>,
    pub use_direct_io: bool,
    pub io_timeout_secs: f64,
    pub description: &'static str,
}

/// Bestimmt das empfohlene Geräte-Profil anhand von Bus-Typ und Medientyp.
pub fn recommend_profile(volume: &VolumeInfo) -> DeviceProfile {
    match (volume.bus_type, volume.media_type) {
        (BusType::Usb, _) | (BusType::SdMmc, _) => DeviceProfile::Usb,
        (BusType::Nvme, _) => DeviceProfile::Ssd,
        (_, MediaType::Ssd) => DeviceProfile::Ssd,
        (_, MediaType::Hdd) => DeviceProfile::Hdd,
        _ => DeviceProfile::Ssd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_profile_resolution_and_presets() {
        let nvme = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Nvme,
            media_type: MediaType::Ssd,
            max_file_size_bytes: None,
        };
        assert_eq!(DeviceProfile::Auto.resolve(&nvme), DeviceProfile::Ssd);
        let ssd_preset = DeviceProfile::Auto.preset(&nvme);
        assert_eq!(ssd_preset.patterns, vec![PatternType::Random]);
        assert_eq!(ssd_preset.chunk_size_bytes, 32 * 1024 * 1024);
        assert_eq!(ssd_preset.max_file_size_mb, None);

        let hdd = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Sata,
            media_type: MediaType::Hdd,
            max_file_size_bytes: None,
        };
        assert_eq!(DeviceProfile::Auto.resolve(&hdd), DeviceProfile::Hdd);
        let hdd_preset = DeviceProfile::Auto.preset(&hdd);
        assert_eq!(hdd_preset.patterns.len(), 4);

        let usb_fat32 = VolumeInfo {
            filesystem: Some("FAT32".to_string()),
            bus_type: BusType::Usb,
            media_type: MediaType::Unknown,
            max_file_size_bytes: Some(crate::disk_info::FAT32_MAX_FILE_SIZE_BYTES),
        };
        assert_eq!(DeviceProfile::Auto.resolve(&usb_fat32), DeviceProfile::Usb);
        let usb_preset = DeviceProfile::Auto.preset(&usb_fat32);
        assert_eq!(usb_preset.patterns, vec![PatternType::Random]);
        assert_eq!(usb_preset.chunk_size_bytes, 8 * 1024 * 1024);
        assert_eq!(usb_preset.max_file_size_mb, Some(2048));
        assert_eq!(usb_preset.io_timeout_secs, 60.0);
    }

    #[test]
    fn test_profile_from_str_name() {
        assert_eq!(DeviceProfile::from_str_name("auto"), Some(DeviceProfile::Auto));
        assert_eq!(DeviceProfile::from_str_name("nvme"), Some(DeviceProfile::Ssd));
        assert_eq!(DeviceProfile::from_str_name("SSD"), Some(DeviceProfile::Ssd));
        assert_eq!(DeviceProfile::from_str_name("hdd"), Some(DeviceProfile::Hdd));
        assert_eq!(DeviceProfile::from_str_name("usb"), Some(DeviceProfile::Usb));
        assert_eq!(DeviceProfile::from_str_name("invalid"), None);
    }
}
