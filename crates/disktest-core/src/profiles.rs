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

/// Konkrete Muster-Empfehlung inklusive Laufwerksbezeichnung und Begründung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternRecommendation {
    pub drive_label: String,
    pub filesystem: Option<String>,
    pub bus_type: BusType,
    pub media_type: MediaType,
    pub profile: DeviceProfile,
    pub patterns: Vec<PatternType>,
    pub chunk_size_bytes: usize,
    pub max_file_size_mb: Option<u64>,
    pub reason: String,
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

/// Gibt eine menschenlesbare Laufwerksbezeichnung für UI und CLI zurück.
pub fn drive_type_label(volume: &VolumeInfo) -> String {
    match (volume.bus_type, volume.media_type) {
        (BusType::Usb, MediaType::Ssd) => "USB-SSD".to_string(),
        (BusType::Usb, MediaType::Hdd) => "USB-HDD".to_string(),
        (BusType::Usb, _) => "USB-Laufwerk".to_string(),
        (BusType::SdMmc, _) => "SD/MMC-Karte".to_string(),
        (BusType::Nvme, _) => "NVMe SSD".to_string(),
        (BusType::Sata, MediaType::Ssd) => "SATA SSD".to_string(),
        (BusType::Sata, MediaType::Hdd) => "SATA HDD".to_string(),
        (BusType::Sas, MediaType::Ssd) => "SAS SSD".to_string(),
        (BusType::Sas, MediaType::Hdd) => "SAS HDD".to_string(),
        (BusType::Virtual, _) => "Virtuelles Laufwerk".to_string(),
        (_, MediaType::Ssd) => "SSD".to_string(),
        (_, MediaType::Hdd) => "HDD".to_string(),
        (bus, _) if bus != BusType::Unknown => format!("{}-Laufwerk", bus.display_name()),
        _ => "Unbekanntes Laufwerk".to_string(),
    }
}

/// Erzeugt eine vollständige Muster-Empfehlung samt Begründung für das erkannte Laufwerk.
pub fn recommend_patterns_for_volume(volume: &VolumeInfo) -> PatternRecommendation {
    let preset = DeviceProfile::Auto.preset(volume);
    let drive_label = drive_type_label(volume);
    let reason = match (volume.bus_type, volume.media_type) {
        (BusType::Usb, _) | (BusType::SdMmc, _) => {
            "USB-/Wechsellaufwerk erkannt – 1× Random erkennt zuverlässig Fake-Kapazitäten und schont Flash-Speicher (8 MB Chunks)."
        }
        (BusType::Nvme, _) | (_, MediaType::Ssd) => {
            "SSD/NVMe erkannt – 1× Random spart ~80 % TBW und umgeht Controller-Kompression sowie Zero-Page-Optimierung."
        }
        (_, MediaType::Hdd) => {
            "Klassische Magnetplatte (HDD) erkannt – 4 deterministische Bitmuster (0x00, 0xFF, 0xAA, 0x55) prüfen alle Magnetisierungszustände."
        }
        _ => {
            "Laufwerkstyp nicht eindeutig erkennbar – 1× Random wird als sicherer, flash-schonender Standard empfohlen."
        }
    }
    .to_string();

    PatternRecommendation {
        drive_label,
        filesystem: volume.filesystem.clone(),
        bus_type: volume.bus_type,
        media_type: volume.media_type,
        profile: preset.profile,
        patterns: preset.patterns,
        chunk_size_bytes: preset.chunk_size_bytes,
        max_file_size_mb: preset.max_file_size_mb,
        reason,
    }
}

/// Prüft, ob die gewählten Muster vom erkannten Laufwerkstyp abweichen.
///
/// Gibt `Some(Hinweis)` zurück, wenn eine Anpassung sinnvoll ist, sonst `None`.
pub fn evaluate_pattern_selection(volume: &VolumeInfo, selected: &[PatternType]) -> Option<String> {
    if selected.is_empty() {
        return None;
    }

    match (volume.bus_type, volume.media_type) {
        (BusType::Usb, _) | (BusType::SdMmc, _) => {
            if !selected.contains(&PatternType::Random) || selected.len() > 1 {
                Some(
                    "Für USB-/Wechsellaufwerke wird 1× Random (RND) empfohlen: es erkennt Fake-Kapazitäten zuverlässig und vermeidet unnötigen Flash-Verschleiß."
                        .to_string(),
                )
            } else {
                None
            }
        }
        (BusType::Nvme, _) | (_, MediaType::Ssd) => {
            if !selected.contains(&PatternType::Random) || selected.len() > 1 {
                Some(
                    "Für SSD/NVMe-Laufwerke wird 1× Random (RND) empfohlen: es spart ~80 % TBW und umgeht Controller-Kompression sowie Zero-Page-Optimierung."
                        .to_string(),
                )
            } else {
                None
            }
        }
        (_, MediaType::Hdd) => {
            let has_all_hdd_patterns = DEFAULT_GUI_PATTERNS
                .iter()
                .all(|pat| selected.contains(pat));
            if !has_all_hdd_patterns {
                Some(
                    "Für klassische Festplatten (HDD) werden alle 4 deterministischen Bitmuster (0x00, 0xFF, 0xAA, 0x55) empfohlen."
                        .to_string(),
                )
            } else {
                None
            }
        }
        _ => None,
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

    #[test]
    fn test_drive_type_label_and_recommendation() {
        let nvme = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Nvme,
            media_type: MediaType::Ssd,
            max_file_size_bytes: None,
        };
        assert_eq!(drive_type_label(&nvme), "NVMe SSD");
        let rec_nvme = recommend_patterns_for_volume(&nvme);
        assert_eq!(rec_nvme.patterns, vec![PatternType::Random]);
        assert_eq!(rec_nvme.profile, DeviceProfile::Ssd);
        assert!(rec_nvme.reason.contains("TBW"));

        let sata_ssd = VolumeInfo {
            filesystem: Some("ext4".to_string()),
            bus_type: BusType::Sata,
            media_type: MediaType::Ssd,
            max_file_size_bytes: None,
        };
        assert_eq!(drive_type_label(&sata_ssd), "SATA SSD");
        assert_eq!(recommend_patterns_for_volume(&sata_ssd).patterns, vec![PatternType::Random]);

        let sata_hdd = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Sata,
            media_type: MediaType::Hdd,
            max_file_size_bytes: None,
        };
        assert_eq!(drive_type_label(&sata_hdd), "SATA HDD");
        let rec_hdd = recommend_patterns_for_volume(&sata_hdd);
        assert_eq!(rec_hdd.patterns, DEFAULT_GUI_PATTERNS.to_vec());
        assert!(rec_hdd.reason.contains("Magnetplatte"));

        let usb_fat32 = VolumeInfo {
            filesystem: Some("FAT32".to_string()),
            bus_type: BusType::Usb,
            media_type: MediaType::Unknown,
            max_file_size_bytes: Some(crate::disk_info::FAT32_MAX_FILE_SIZE_BYTES),
        };
        assert_eq!(drive_type_label(&usb_fat32), "USB-Laufwerk");
        let rec_usb = recommend_patterns_for_volume(&usb_fat32);
        assert_eq!(rec_usb.patterns, vec![PatternType::Random]);
        assert_eq!(rec_usb.chunk_size_bytes, 8 * 1024 * 1024);
        assert_eq!(rec_usb.max_file_size_mb, Some(2048));
        assert!(rec_usb.reason.contains("Fake-Kapazitäten"));

        let unknown = VolumeInfo::unknown();
        assert_eq!(drive_type_label(&unknown), "Unbekanntes Laufwerk");
        let rec_unknown = recommend_patterns_for_volume(&unknown);
        assert_eq!(rec_unknown.patterns, vec![PatternType::Random]);
        assert!(rec_unknown.reason.contains("nicht eindeutig"));
    }

    #[test]
    fn test_evaluate_pattern_selection() {
        let nvme = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Nvme,
            media_type: MediaType::Ssd,
            max_file_size_bytes: None,
        };
        assert!(evaluate_pattern_selection(&nvme, &[PatternType::Random]).is_none());
        assert!(evaluate_pattern_selection(&nvme, &[PatternType::Zero]).is_some());
        assert!(evaluate_pattern_selection(&nvme, &[PatternType::Zero, PatternType::Random]).is_some());

        let usb = VolumeInfo {
            filesystem: Some("exFAT".to_string()),
            bus_type: BusType::Usb,
            media_type: MediaType::Unknown,
            max_file_size_bytes: None,
        };
        assert!(evaluate_pattern_selection(&usb, &[PatternType::Random]).is_none());
        assert!(evaluate_pattern_selection(&usb, &DEFAULT_GUI_PATTERNS).is_some());

        let hdd = VolumeInfo {
            filesystem: Some("NTFS".to_string()),
            bus_type: BusType::Sata,
            media_type: MediaType::Hdd,
            max_file_size_bytes: None,
        };
        assert!(evaluate_pattern_selection(&hdd, &DEFAULT_GUI_PATTERNS).is_none());
        assert!(evaluate_pattern_selection(&hdd, &[PatternType::Random]).is_some());

        let unknown = VolumeInfo::unknown();
        assert!(evaluate_pattern_selection(&unknown, &[PatternType::Zero]).is_none());
        assert!(evaluate_pattern_selection(&unknown, &[PatternType::Random]).is_none());
    }
}
