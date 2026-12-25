//! Core-Bibliothek für DiskTest.
//!
//! Bietet plattformübergreifende Logik für nicht-destruktive Festplattentests:
//! Bitmuster-Generierung, Direct I/O, Double-Buffering, Laufwerks-/FAT32-Erkennung,
//! Geräte-Profile, NVMe-Health-Snapshots, Fake-Kapazitäts-Probe, Datei-Verwaltung,
//! Analyse/Recovery, atomare Session-Persistenz, Logging, Einstellungen und Test-Engine.

pub mod disk_info;
pub mod engine;
pub mod error;
pub mod file_analyzer;
pub mod file_manager;
pub mod health;
pub mod logger;
pub mod patterns;
pub mod platform;
pub mod probe;
pub mod profiles;
pub mod session;
pub mod settings;

pub use disk_info::{
    default_user_log_dir, format_bytes, format_bytes_per_second, format_duration,
    format_speed_mbps, get_disk_info_summary, get_disk_space, get_drive_letter, get_volume_info,
    is_valid_path, is_writable, list_available_drives, BusType, DiskInfoSummary, DiskSpace,
    MediaType, VolumeInfo, FAT32_MAX_FILE_SIZE_BYTES, FAT32_RECOMMENDED_MAX_FILE_SIZE_BYTES,
};
pub use engine::{
    EngineControl, ErrorEvent, TestConfig, TestEngine, TestEvent, TestState, TestSummary,
    DEFAULT_CHUNK_SIZE, IO_TIMEOUT_WARNING_SECS, SPEED_WINDOW,
};
pub use error::{DiskTestError, Result};
pub use file_analyzer::{CategorizedFiles, FileAnalysisResult, FileAnalyzer};
pub use file_manager::{FileManager, FILE_PREFIX, FILE_SUFFIX, MAX_FILE_COUNT};
pub use health::{parse_nvme_health_log, query_drive_health, DriveHealthSnapshot, HealthDelta};
pub use logger::{DiskTestLogger, LogEntry, LogLevel};
pub use patterns::{
    detect_pattern_from_sample, PatternGenerator, PatternType, DEFAULT_GUI_PATTERNS,
    PATTERN_SEQUENCE,
};
pub use probe::{
    delete_probe_files, run_fake_capacity_probe, ProbeConfig, ProbeProgress, ProbeResult,
    DEFAULT_PROBE_SIZE_BYTES, PROBE_PREFIX, PROBE_SUFFIX,
};
pub use profiles::{
    drive_type_label, evaluate_pattern_selection, recommend_patterns_for_volume, recommend_profile,
    DeviceProfile, PatternRecommendation, ProfilePreset, ALL_PROFILES,
};
pub use session::{
    check_path_for_session, scan_drives_for_sessions, ScannedSession, SessionData, SessionError,
    SessionManager, SESSION_FILENAME, SESSION_VERSION,
};
pub use settings::{AppSettings, RecentSession, ScanDepth, ThemeMode};
