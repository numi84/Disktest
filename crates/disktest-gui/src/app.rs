use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use disktest_core::{
    check_path_for_session, default_user_log_dir, evaluate_pattern_selection, format_bytes,
    format_duration, format_speed_mbps, get_disk_space, get_volume_info, list_available_drives,
    recommend_patterns_for_volume, run_fake_capacity_probe, scan_drives_for_sessions, AppSettings,
    DeviceProfile, DriveHealthSnapshot, EngineControl, FileAnalysisResult, FileAnalyzer,
    FileManager, LogEntry, LogLevel, PatternRecommendation, PatternType, ProbeConfig,
    ProbeProgress, ProbeResult, ScannedSession, SessionData, SessionManager, TestConfig,
    TestEngine, TestEvent, TestState, TestSummary, ThemeMode, VolumeInfo, DEFAULT_GUI_PATTERNS,
    PATTERN_SEQUENCE,
};
use egui::{Context, Key, Modifiers, ThemePreference};

pub const MAX_LOG_ENTRIES: usize = 1000;

#[derive(Debug, Clone)]
pub struct RecoveryInfo {
    pub target_path: PathBuf,
    pub file_size_bytes: u64,
    pub expected_size_mb: u64,
    pub file_count: usize,
    pub complete_count: usize,
    pub smaller_consistent_count: usize,
    pub corrupted_count: usize,
    pub total_size_gb: f64,
    pub detected_pattern: Option<String>,
    pub smaller_files: Vec<FileAnalysisResult>,
    pub overwrite_corrupted: bool,
    pub expand_smaller: bool,
    pub start_after_recovery: bool,
}

#[derive(Debug, Clone)]
pub enum ExpansionMsg {
    FileProgress {
        current_file: usize,
        total_files: usize,
        filename: String,
    },
    BytesProgress {
        current_bytes: u64,
        total_bytes: u64,
    },
    Finished {
        success_count: usize,
        error_count: usize,
    },
}

#[derive(Debug, Clone)]
pub enum ProbeMsg {
    Progress(ProbeProgress),
    Finished(Result<ProbeResult, String>),
}

#[derive(Debug, Clone)]
pub struct ProbeDialogState {
    pub size_gb: f64,
    pub running: bool,
    pub phase: String,
    pub percent: f32,
    pub speed_text: String,
    pub result: Option<ProbeResult>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ActiveDialog {
    Probe(ProbeDialogState),
    DriveSelection {
        drives: Vec<PathBuf>,
        selected: String,
        selected_volume: VolumeInfo,
        cached_selected: String,
    },
    PatternSuggestionConfirm {
        recommendation: PatternRecommendation,
        advice: String,
        current_patterns: Vec<PatternType>,
    },
    MultiSessionSelection {
        sessions: Vec<ScannedSession>,
        selected_index: usize,
        new_drive: bool,
    },
    SessionRestore {
        session: SessionData,
    },
    FileRecovery(RecoveryInfo),
    FileExpansion {
        filename: String,
        current_file: usize,
        total_files: usize,
        file_percent: f32,
        done: bool,
        success_count: usize,
        error_count: usize,
        pending_target: PathBuf,
        pending_file_size: u64,
        pending_overwrite: bool,
    },
    DeleteFiles {
        target_path: PathBuf,
        file_count: usize,
        total_size_bytes: u64,
    },
    StopConfirmation,
    ErrorDetail,
    PatternRemovalConfirm {
        removed_names: Vec<String>,
        new_selected: HashSet<PatternType>,
        new_completed: Vec<String>,
    },
    CloseWhileRunning,
    Completion {
        summary: TestSummary,
    },
    Message {
        title: String,
        body: String,
        is_error: bool,
    },
    About,
}

#[derive(Debug, Clone)]
pub struct DisplayError {
    pub filename: String,
    pub pattern: String,
    pub phase: String,
    pub details: String,
}

pub struct DiskTestApp {
    // Einstellungen & Pfade
    pub settings: AppSettings,
    pub available_drives: Vec<PathBuf>,
    pub target_path: String,
    pub test_size_gb: f64,
    pub max_available_gb: f64,
    pub whole_drive: bool,
    pub file_size_mb: u64,
    pub chunk_size_mb: usize,
    pub device_profile: DeviceProfile,
    pub volume_info: VolumeInfo,
    pub last_detected_path: String,
    pub patterns_manually_overridden: bool,
    pub log_in_userdir: bool,
    pub selected_patterns: HashSet<PatternType>,
    pub completed_patterns: Vec<String>,
    pub health_start: Option<DriveHealthSnapshot>,
    pub health_end: Option<DriveHealthSnapshot>,

    // Cached Status
    pub existing_files_count: usize,
    pub existing_files_size: u64,
    pub free_space_label: String,
    pub session_label: String,
    pub status_message: String,

    // Engine & Threads
    pub test_state: TestState,
    pub engine_control: Option<EngineControl>,
    pub engine_rx: Option<Receiver<TestEvent>>,
    pub engine_handle: Option<JoinHandle<()>>,
    pub paused_session: Option<SessionData>,
    pub resume_mode: bool,

    // Startup-Scan
    pub scan_rx: Option<Receiver<Vec<ScannedSession>>>,
    pub scanning: bool,

    // File-Expansion Worker
    pub expansion_rx: Option<Receiver<ExpansionMsg>>,

    // Fake-Kapazitäts-Probe Worker
    pub probe_rx: Option<Receiver<ProbeMsg>>,
    pub probe_cancel: Option<Arc<AtomicBool>>,

    // Fortschritts-Anzeigen
    pub test_percent: f32,
    pub phase_percent: f32,
    pub file_percent: f32,
    pub eta_text: String,
    pub pattern_text: String,
    pub phase_text: String,
    pub file_text: String,
    pub speed_text: String,
    pub errors: Vec<DisplayError>,

    // Logs
    pub logs: Vec<LogEntry>,
    pub log_auto_scroll: bool,

    // Dialoge & Fenstersteuerung
    pub dialog: Option<ActiveDialog>,
    pub allow_close: bool,
}

impl DiskTestApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = AppSettings::load();
        apply_theme(&cc.egui_ctx, settings.theme);

        let available_drives = list_available_drives();
        let initial_path = if !settings.last_target_path.is_empty()
            && Path::new(&settings.last_target_path).exists()
        {
            settings.last_target_path.clone()
        } else {
            available_drives
                .first()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        };

        let selected_patterns: HashSet<PatternType> = DEFAULT_GUI_PATTERNS.into_iter().collect();

        let mut app = Self {
            settings,
            available_drives,
            target_path: initial_path,
            test_size_gb: 50.0,
            max_available_gb: 100.0,
            whole_drive: false,
            file_size_mb: 1024,
            chunk_size_mb: 32,
            device_profile: DeviceProfile::Auto,
            volume_info: VolumeInfo::unknown(),
            last_detected_path: String::new(),
            patterns_manually_overridden: false,
            log_in_userdir: false,
            selected_patterns,
            completed_patterns: Vec::new(),
            health_start: None,
            health_end: None,
            existing_files_count: 0,
            existing_files_size: 0,
            free_space_label: "Freier Speicher: --".to_string(),
            session_label: String::new(),
            status_message: "Bereit".to_string(),
            test_state: TestState::Idle,
            engine_control: None,
            engine_rx: None,
            engine_handle: None,
            paused_session: None,
            resume_mode: false,
            scan_rx: None,
            scanning: false,
            expansion_rx: None,
            probe_rx: None,
            probe_cancel: None,
            test_percent: 0.0,
            phase_percent: 0.0,
            file_percent: 0.0,
            eta_text: "--".to_string(),
            pattern_text: "--".to_string(),
            phase_text: "--".to_string(),
            file_text: "--".to_string(),
            speed_text: "--".to_string(),
            errors: Vec::new(),
            logs: Vec::new(),
            log_auto_scroll: true,
            dialog: None,
            allow_close: false,
        };

        app.refresh_path_stats();
        app.start_startup_scan(Some(cc.egui_ctx.clone()));
        app
    }

    pub fn add_log(&mut self, level: LogLevel, message: impl Into<String>) {
        self.logs.push(LogEntry::new(level, message));
        if self.logs.len() > MAX_LOG_ENTRIES {
            let overflow = self.logs.len() - MAX_LOG_ENTRIES;
            self.logs.drain(0..overflow);
        }
    }

    pub fn apply_profile(&mut self, profile: DeviceProfile) {
        self.device_profile = profile;
        self.patterns_manually_overridden = false;
        if self.test_state != TestState::Idle || self.resume_mode {
            return;
        }
        let preset = profile.preset(&self.volume_info);
        self.selected_patterns = preset.patterns.into_iter().collect();
        self.chunk_size_mb = (preset.chunk_size_bytes / (1024 * 1024)).max(1);
        if let Some(cap) = preset.max_file_size_mb {
            if self.file_size_mb > cap {
                self.file_size_mb = cap;
            }
        }
        self.add_log(
            LogLevel::Info,
            format!("Profil angewendet: {} ({})", preset.profile.display_name(), preset.description),
        );
    }

    pub fn apply_recommended_patterns(&mut self) {
        self.device_profile = DeviceProfile::Auto;
        self.patterns_manually_overridden = false;
        if self.test_state != TestState::Idle || self.resume_mode {
            return;
        }
        let rec = recommend_patterns_for_volume(&self.volume_info);
        self.selected_patterns = rec.patterns.iter().copied().collect();
        self.chunk_size_mb = (rec.chunk_size_bytes / (1024 * 1024)).max(1);
        if let Some(cap) = rec.max_file_size_mb {
            if self.file_size_mb > cap {
                self.file_size_mb = cap;
            }
        }
        let codes: Vec<&str> = rec.patterns.iter().map(|p| p.as_code()).collect();
        self.add_log(
            LogLevel::Info,
            format!(
                "Empfehlung übernommen ({}): {} – {}",
                rec.drive_label,
                codes.join(", "),
                rec.reason
            ),
        );
    }

    pub fn open_probe_dialog(&mut self) {
        let default_size = self.max_available_gb.clamp(0.1, 1.0);
        self.dialog = Some(ActiveDialog::Probe(ProbeDialogState {
            size_gb: default_size,
            running: false,
            phase: String::new(),
            percent: 0.0,
            speed_text: "--".to_string(),
            result: None,
            error: None,
        }));
    }

    pub fn start_probe(&mut self, size_gb: f64, ctx: &Context) {
        let target = PathBuf::from(&self.target_path);
        if self.target_path.is_empty() || !target.exists() || !target.is_dir() {
            if let Some(ActiveDialog::Probe(ref mut st)) = self.dialog {
                st.error = Some("Bitte wählen Sie zuerst einen gültigen Zielpfad.".to_string());
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.probe_rx = Some(rx);
        self.probe_cancel = Some(cancel.clone());

        if let Some(ActiveDialog::Probe(ref mut st)) = self.dialog {
            st.running = true;
            st.phase = "Vorbereitung".to_string();
            st.percent = 0.0;
            st.result = None;
            st.error = None;
        }

        let cfg = ProbeConfig {
            target_path: target,
            probe_size_bytes: Some((size_gb * 1024.0 * 1024.0 * 1024.0) as u64),
            block_size_bytes: 1024 * 1024,
            cleanup: true,
            use_direct_io: true,
        };
        let ctx_thread = ctx.clone();
        thread::spawn(move || {
            let res = run_fake_capacity_probe(&cfg, &cancel, |p| {
                let _ = tx.send(ProbeMsg::Progress(p));
                ctx_thread.request_repaint();
            })
            .map_err(|e| e.to_string());
            let _ = tx.send(ProbeMsg::Finished(res));
            ctx_thread.request_repaint();
        });
    }

    pub fn cancel_probe(&mut self) {
        if let Some(ref cancel) = self.probe_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn refresh_path_stats(&mut self) {
        let target_buf = PathBuf::from(&self.target_path);
        let p = target_buf.as_path();
        if self.target_path.is_empty() || !p.exists() || !p.is_dir() {
            self.free_space_label = "Freier Speicher: --".to_string();
            self.max_available_gb = 1.0;
            self.existing_files_count = 0;
            self.existing_files_size = 0;
            self.volume_info = VolumeInfo::unknown();
            return;
        }

        self.volume_info = get_volume_info(p);
        let path_changed = self.last_detected_path != self.target_path;
        if path_changed {
            self.last_detected_path = self.target_path.clone();
            if self.test_state == TestState::Idle && !self.resume_mode {
                self.patterns_manually_overridden = false;
            }
        }
        if self.volume_info.is_fat32() && self.file_size_mb > 2048 {
            self.file_size_mb = 2048;
            self.add_log(
                LogLevel::Warning,
                "FAT32 erkannt: Dateigröße automatisch auf 2048 MB begrenzt (4-GB-Limit).",
            );
        }
        if self.device_profile == DeviceProfile::Auto
            && self.test_state == TestState::Idle
            && !self.resume_mode
            && !self.patterns_manually_overridden
        {
            let rec = recommend_patterns_for_volume(&self.volume_info);
            self.selected_patterns = rec.patterns.iter().copied().collect();
            self.chunk_size_mb = (rec.chunk_size_bytes / (1024 * 1024)).max(1);
            if path_changed {
                let codes: Vec<&str> = rec.patterns.iter().map(|p| p.as_code()).collect();
                self.add_log(
                    LogLevel::Info,
                    format!(
                        "Laufwerk erkannt: {} | Empfohlene Muster: {} – {}",
                        rec.drive_label,
                        codes.join(", "),
                        rec.reason
                    ),
                );
            }
        }

        let file_size_bytes = self.file_size_mb.max(128) * 1024 * 1024;
        if let Ok(fm) = FileManager::new(p, file_size_bytes, None) {
            self.existing_files_count = fm.count_existing_files();
            self.existing_files_size = fm.get_existing_files_size();
        } else {
            self.existing_files_count = 0;
            self.existing_files_size = 0;
        }

        match get_disk_space(p) {
            Ok(space) => {
                let avail_bytes = space.free_bytes.saturating_add(self.existing_files_size);
                let avail_gb = (avail_bytes as f64 / (1024.0 * 1024.0 * 1024.0)).max(0.1);
                self.max_available_gb = avail_gb;
                self.free_space_label = format!("Freier Speicher: {:.1} GB", avail_gb);
                if self.whole_drive || self.test_size_gb > avail_gb {
                    self.test_size_gb = avail_gb;
                }
            }
            Err(_) => {
                self.free_space_label = "Freier Speicher: Fehler".to_string();
            }
        }
    }

    pub fn start_startup_scan(&mut self, ctx: Option<Context>) {
        let (tx, rx) = mpsc::channel();
        let scan_enabled = self.settings.session_scan_enabled;
        let recent = self.settings.recent_session_paths();
        let depth = self.settings.session_scan_depth;
        let timeout_ms = self.settings.session_scan_timeout_ms;
        let fallback_path = self.target_path.clone();
        let file_size_bytes = self.file_size_mb * 1024 * 1024;
        let chunk_size = (self.chunk_size_mb * 1024 * 1024)
            .min(file_size_bytes as usize)
            .max(4096);

        self.scan_rx = Some(rx);
        self.scanning = true;
        self.status_message = "Suche nach bestehenden Sessions...".to_string();

        thread::spawn(move || {
            let found = if scan_enabled {
                scan_drives_for_sessions(&recent, depth, timeout_ms, file_size_bytes, chunk_size)
            } else if !fallback_path.is_empty() {
                check_path_for_session(Path::new(&fallback_path), file_size_bytes, chunk_size)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            let _ = tx.send(found);
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }

    pub fn ordered_selected_patterns(&self) -> Vec<PatternType> {
        PATTERN_SEQUENCE
            .into_iter()
            .filter(|p| self.selected_patterns.contains(p))
            .collect()
    }

    pub fn set_theme(&mut self, ctx: &Context, theme: ThemeMode) {
        self.settings.theme = theme;
        apply_theme(ctx, theme);
        let _ = self.settings.save();
    }

    pub fn handle_start_or_resume(&mut self, ctx: &Context) {
        if self.test_state == TestState::Paused {
            if let Some(ref ctrl) = self.engine_control {
                ctrl.resume();
                self.test_state = TestState::Running;
                self.status_message = "Test fortgesetzt".to_string();
                self.add_log(LogLevel::Info, "Test fortgesetzt");
                return;
            }
            if let Some(session) = self.paused_session.take() {
                self.launch_resumed_session(session, ctx);
                return;
            }
        }

        if self.test_state != TestState::Idle {
            return;
        }

        let target = PathBuf::from(&self.target_path);
        if self.target_path.is_empty() || !target.exists() || !target.is_dir() {
            self.dialog = Some(ActiveDialog::Message {
                title: "Ungültiger Pfad".to_string(),
                body: "Bitte wählen Sie einen gültigen Zielpfad aus.".to_string(),
                is_error: true,
            });
            return;
        }

        if self.test_size_gb <= 0.0 {
            self.dialog = Some(ActiveDialog::Message {
                title: "Ungültige Testgröße".to_string(),
                body: "Die Testgröße muss größer als 0 sein.".to_string(),
                is_error: true,
            });
            return;
        }

        let selected = self.ordered_selected_patterns();
        if selected.is_empty() {
            self.dialog = Some(ActiveDialog::Message {
                title: "Keine Muster ausgewählt".to_string(),
                body: "Bitte wählen Sie mindestens ein Testmuster aus.".to_string(),
                is_error: true,
            });
            return;
        }

        let file_size_bytes = self.file_size_mb * 1024 * 1024;
        if let Ok(fm) = FileManager::new(&target, file_size_bytes, None) {
            if fm.files_exist() {
                self.open_file_recovery_dialog(&target, file_size_bytes, true);
                return;
            }
        }

        self.check_pattern_suggestion_or_launch(ctx);
    }

    pub fn check_pattern_suggestion_or_launch(&mut self, ctx: &Context) {
        let target = PathBuf::from(&self.target_path);
        self.volume_info = get_volume_info(&target);
        let current_patterns = self.ordered_selected_patterns();
        if let Some(advice) = evaluate_pattern_selection(&self.volume_info, &current_patterns) {
            let recommendation = recommend_patterns_for_volume(&self.volume_info);
            self.dialog = Some(ActiveDialog::PatternSuggestionConfirm {
                recommendation,
                advice,
                current_patterns,
            });
            return;
        }
        self.launch_new_test(ctx);
    }

    pub fn launch_new_test(&mut self, ctx: &Context) {
        let target = PathBuf::from(&self.target_path);
        let file_size_bytes = self.file_size_mb * 1024 * 1024;
        let total_size_bytes = (self.test_size_gb * 1024.0 * 1024.0 * 1024.0) as u64;

        // Speicherplatz prüfen
        if let (Ok(space), Ok(fm)) = (
            get_disk_space(&target),
            FileManager::new(&target, file_size_bytes, None),
        ) {
            let existing = fm.get_existing_files_size();
            let available = space.free_bytes.saturating_add(existing);
            if total_size_bytes > available {
                self.dialog = Some(ActiveDialog::Message {
                    title: "Nicht genügend Speicherplatz".to_string(),
                    body: format!(
                        "Angefordert: {:.1} GB\nVerfügbar: {} (Frei: {} + Testdateien: {})",
                        self.test_size_gb,
                        format_bytes(available),
                        format_bytes(space.free_bytes),
                        format_bytes(existing)
                    ),
                    is_error: true,
                });
                return;
            }
        }

        self.settings.set_last_path(&self.target_path);
        self.settings.add_recent_session(&self.target_path);
        let _ = self.settings.save();

        let mut cfg = TestConfig::new(&target, file_size_bytes, total_size_bytes);
        cfg.chunk_size = (self.chunk_size_mb * 1024 * 1024)
            .min(file_size_bytes as usize)
            .max(4096);
        cfg.selected_patterns = self.ordered_selected_patterns();
        if self.log_in_userdir {
            cfg.log_dir = Some(default_user_log_dir());
        }

        self.errors.clear();
        self.completed_patterns.clear();
        self.health_start = None;
        self.health_end = None;
        self.reset_progress_display();
        self.resume_mode = false;
        self.session_label = format!("Session: {}", target.join("disktest_session.json").display());

        self.spawn_engine(cfg, ctx);
    }

    pub fn launch_resumed_session(&mut self, mut session: SessionData, ctx: &Context) {
        let target = PathBuf::from(&session.target_path);
        let file_size_bytes =
            ((session.file_size_gb * 1024.0 * 1024.0 * 1024.0).round() as u64).max(1);

        // Aktuelle Testgröße aus GUI übernehmen
        let new_file_count = (self.test_size_gb / session.file_size_gb).floor().max(1.0) as usize;
        if new_file_count != session.file_count {
            session.total_size_gb = self.test_size_gb;
            session.file_count = new_file_count;
            self.add_log(
                LogLevel::Info,
                format!(
                    "Testgröße angepasst: {:.1} GB ({new_file_count} Dateien)",
                    self.test_size_gb
                ),
            );
        }

        let selected = self.ordered_selected_patterns();
        session.selected_patterns = selected.iter().map(|p| p.as_code().to_string()).collect();
        session.completed_patterns = self.completed_patterns.clone();

        // Dateinamen-Migration & Lückenprüfung
        if let Ok(fm) = FileManager::new(&target, file_size_bytes, Some(session.file_count)) {
            let (renamed, _) = fm.migrate_old_filenames();
            if renamed > 0 {
                self.add_log(
                    LogLevel::Info,
                    format!("Migration: {renamed} Dateien auf neues Namensschema umbenannt"),
                );
            }
        }
        let chunk_size = session
            .chunk_size
            .unwrap_or(self.chunk_size_mb * 1024 * 1024)
            .min(file_size_bytes as usize)
            .max(4096);
        if let Ok(analyzer) = FileAnalyzer::new(&target, file_size_bytes, chunk_size) {
            let results = analyzer.analyze_existing_files();
            if let Ok((filled, _)) =
                analyzer.fill_missing_files(&results, session.file_count, |_, _, _| {})
            {
                if filled > 0 {
                    self.add_log(
                        LogLevel::Info,
                        format!("{filled} fehlende Datei(en) (Lücken) gefüllt"),
                    );
                }
            }
        }

        self.settings.add_recent_session(&session.target_path);
        let _ = self.settings.save();

        let total_size_bytes =
            ((session.total_size_gb * 1024.0 * 1024.0 * 1024.0).round() as u64).max(file_size_bytes);
        let mut cfg = TestConfig::new(&target, file_size_bytes, total_size_bytes);
        cfg.chunk_size = chunk_size;
        cfg.selected_patterns = selected;
        cfg.resume_session = Some(session);
        if self.log_in_userdir {
            cfg.log_dir = Some(default_user_log_dir());
        }

        self.resume_mode = false;
        self.spawn_engine(cfg, ctx);
    }

    fn spawn_engine(&mut self, config: TestConfig, ctx: &Context) {
        match TestEngine::new(config) {
            Ok((engine, control)) => {
                let (tx, rx) = mpsc::channel();
                self.engine_control = Some(control);
                self.engine_rx = Some(rx);
                self.test_state = TestState::Running;
                self.status_message = "Test läuft...".to_string();

                let ctx_thread = ctx.clone();
                let handle = thread::spawn(move || {
                    let _ = engine.run(|ev| {
                        let _ = tx.send(ev);
                        ctx_thread.request_repaint();
                    });
                    ctx_thread.request_repaint();
                });
                self.engine_handle = Some(handle);
            }
            Err(err) => {
                self.add_log(LogLevel::Error, format!("Start fehlgeschlagen: {err}"));
                self.dialog = Some(ActiveDialog::Message {
                    title: "Fehler beim Start".to_string(),
                    body: err.to_string(),
                    is_error: true,
                });
            }
        }
    }

    pub fn handle_pause(&mut self) {
        if let Some(ref ctrl) = self.engine_control {
            if self.test_state == TestState::Running {
                ctrl.pause();
                self.status_message = "Pausiere nach aktuellem Chunk...".to_string();
                self.add_log(LogLevel::Info, "Pause angefordert");
            }
        }
    }

    pub fn handle_pause_after_file(&mut self) {
        if let Some(ref ctrl) = self.engine_control {
            if self.test_state == TestState::Running {
                ctrl.pause_after_file();
                self.status_message = "Pausiere nach aktueller Datei...".to_string();
                self.add_log(LogLevel::Info, "Pause nach aktueller Datei angefordert");
            }
        }
    }

    pub fn handle_stop_confirmed(&mut self) {
        if let Some(ref ctrl) = self.engine_control {
            ctrl.stop();
        }
        if let Some(handle) = self.engine_handle.take() {
            let _ = handle.join();
        }
        self.engine_control = None;
        self.engine_rx = None;
        self.paused_session = None;
        self.resume_mode = false;
        self.test_state = TestState::Idle;

        if !self.target_path.is_empty() {
            let sm = SessionManager::new(&self.target_path);
            let _ = sm.delete();
        }
        self.session_label.clear();
        self.status_message = "Bereit".to_string();
        self.add_log(LogLevel::Warning, "Test abgebrochen");
        self.refresh_path_stats();
    }

    pub fn handle_delete_files_request(&mut self) {
        let target = PathBuf::from(&self.target_path);
        if self.target_path.is_empty() || !target.exists() {
            return;
        }
        let file_size_bytes = self.file_size_mb * 1024 * 1024;
        if let Ok(fm) = FileManager::new(&target, file_size_bytes, None) {
            let count = fm.count_existing_files();
            if count == 0 {
                self.dialog = Some(ActiveDialog::Message {
                    title: "Keine Dateien".to_string(),
                    body: "Es wurden keine Testdateien gefunden.".to_string(),
                    is_error: false,
                });
                return;
            }
            let size = fm.get_existing_files_size();
            self.dialog = Some(ActiveDialog::DeleteFiles {
                target_path: target,
                file_count: count,
                total_size_bytes: size,
            });
        }
    }

    pub fn execute_delete_files(&mut self, target_path: &Path) {
        if let Ok(fm) = FileManager::new(target_path, 1024 * 1024, None) {
            let size_bytes = fm.get_existing_files_size();
            let (deleted, err_count) = fm.delete_test_files();
            self.add_log(
                if err_count == 0 {
                    LogLevel::Success
                } else {
                    LogLevel::Warning
                },
                format!(
                    "{deleted} Testdateien gelöscht ({}, {err_count} Fehler)",
                    format_bytes(size_bytes)
                ),
            );
            self.refresh_path_stats();
        }
    }

    pub fn load_session_into_paused_ui(&mut self, session: SessionData) {
        self.target_path = session.target_path.clone();
        self.file_size_mb = ((session.file_size_gb * 1024.0).round() as u64).max(128);
        if let Some(cs) = session.chunk_size {
            self.chunk_size_mb = (cs / (1024 * 1024)).max(1);
        }
        self.test_size_gb = session.total_size_gb.max(0.1);
        self.whole_drive = false;
        self.selected_patterns = session.parsed_selected_patterns().into_iter().collect();
        self.completed_patterns = session.completed_patterns.clone();

        self.errors = session
            .errors
            .iter()
            .map(|e| DisplayError {
                filename: e.file.clone(),
                pattern: e.pattern.clone(),
                phase: if e.phase == "write" {
                    "Schreiben".to_string()
                } else {
                    "Verifizierung".to_string()
                },
                details: e.message.clone(),
            })
            .collect();

        let pct = session.get_progress_percentage() as f32;
        self.test_percent = pct;
        let total_p = session.selected_patterns.len().max(1);
        let current_num = (session.completed_patterns.len() + 1).min(total_p);
        let pat_name = PatternType::from_code(&session.current_pattern_name)
            .map(|p| p.display_name().to_string())
            .unwrap_or_else(|| session.current_pattern_name.clone());
        self.pattern_text = format!("{current_num}/{total_p} ({pat_name})");
        self.phase_text = if session.current_phase == "verify" {
            "Verifizieren".to_string()
        } else {
            "Schreiben".to_string()
        };
        self.file_text = format!("{}/{}", session.current_file_index + 1, session.file_count);
        self.session_label = format!(
            "Session: {}",
            Path::new(&session.target_path)
                .join("disktest_session.json")
                .display()
        );
        self.status_message = "Session wiederhergestellt - bereit zum Fortsetzen".to_string();
        self.add_log(
            LogLevel::Info,
            format!("Session wiederhergestellt ({pct:.1}%) - Test pausiert"),
        );

        self.paused_session = Some(session);
        self.test_state = TestState::Paused;
        self.resume_mode = true;
        self.refresh_path_stats();
    }

    pub fn open_file_recovery_dialog(
        &mut self,
        target_path: &Path,
        file_size_bytes: u64,
        start_after_recovery: bool,
    ) {
        let chunk_size = (self.chunk_size_mb * 1024 * 1024)
            .min(file_size_bytes as usize)
            .max(4096);
        let Ok(analyzer) = FileAnalyzer::new(target_path, file_size_bytes, chunk_size) else {
            return;
        };
        let results = analyzer.analyze_existing_files();
        if results.is_empty() {
            return;
        }
        let cat = analyzer.categorize_files(&results);
        let total_size: u64 = results.iter().map(|r| r.actual_size).sum();
        let detected = analyzer
            .estimate_current_pattern(&results)
            .map(|(p, _)| p.display_name().to_string());

        self.dialog = Some(ActiveDialog::FileRecovery(RecoveryInfo {
            target_path: target_path.to_path_buf(),
            file_size_bytes,
            expected_size_mb: file_size_bytes / (1024 * 1024),
            file_count: results.len(),
            complete_count: cat.complete.len(),
            smaller_consistent_count: cat.smaller_consistent.len(),
            corrupted_count: cat.corrupted_incomplete.len(),
            total_size_gb: total_size as f64 / (1024.0 * 1024.0 * 1024.0),
            detected_pattern: detected,
            smaller_files: cat.smaller_consistent,
            overwrite_corrupted: true,
            expand_smaller: true,
            start_after_recovery,
        }));
    }

    pub fn finish_file_recovery(
        &mut self,
        target_path: PathBuf,
        file_size_bytes: u64,
        overwrite_corrupted: bool,
    ) {
        let chunk_size = (self.chunk_size_mb * 1024 * 1024)
            .min(file_size_bytes as usize)
            .max(4096);
        let Ok(analyzer) = FileAnalyzer::new(&target_path, file_size_bytes, chunk_size) else {
            return;
        };
        let mut results = analyzer.analyze_existing_files();
        if let Ok((filled, _)) = analyzer.fill_missing_files(&results, results.len(), |_, _, _| {}) {
            if filled > 0 {
                self.add_log(
                    LogLevel::Info,
                    format!("{filled} fehlende Datei(en) (Lücken) gefüllt"),
                );
                results = analyzer.analyze_existing_files();
            }
        }

        let selected = self.ordered_selected_patterns();
        match analyzer.reconstruct_session(
            &results,
            self.test_size_gb.max(file_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0)),
            selected,
            overwrite_corrupted,
        ) {
            Ok(session) => {
                self.add_log(
                    LogLevel::Success,
                    "Session aus vorhandenen Dateien rekonstruiert",
                );
                self.load_session_into_paused_ui(session);
            }
            Err(err) => {
                self.dialog = Some(ActiveDialog::Message {
                    title: "Recovery fehlgeschlagen".to_string(),
                    body: err.to_string(),
                    is_error: true,
                });
            }
        }
    }

    pub fn start_file_expansion(&mut self, info: RecoveryInfo, ctx: &Context) {
        let (tx, rx) = mpsc::channel();
        self.expansion_rx = Some(rx);
        let total = info.smaller_files.len();
        let target_path = info.target_path.clone();
        let file_size_bytes = info.file_size_bytes;
        let overwrite = info.overwrite_corrupted;
        let files = info.smaller_files;
        let ctx_thread = ctx.clone();
        let exp_chunk_size = self.chunk_size_mb * 1024 * 1024;

        self.dialog = Some(ActiveDialog::FileExpansion {
            filename: "Vorbereitung...".to_string(),
            current_file: 0,
            total_files: total,
            file_percent: 0.0,
            done: false,
            success_count: 0,
            error_count: 0,
            pending_target: target_path.clone(),
            pending_file_size: file_size_bytes,
            pending_overwrite: overwrite,
        });

        thread::spawn(move || {
            let chunk_size = exp_chunk_size.min(file_size_bytes as usize).max(4096);
            let Ok(analyzer) = FileAnalyzer::new(&target_path, file_size_bytes, chunk_size) else {
                let _ = tx.send(ExpansionMsg::Finished {
                    success_count: 0,
                    error_count: total,
                });
                ctx_thread.request_repaint();
                return;
            };
            let mut ok = 0;
            let mut err = 0;
            for (i, item) in files.iter().enumerate() {
                let name = item
                    .filepath
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let _ = tx.send(ExpansionMsg::FileProgress {
                    current_file: i + 1,
                    total_files: total,
                    filename: name,
                });
                ctx_thread.request_repaint();
                if let Some(pat) = item.detected_pattern {
                    let tx_inner = tx.clone();
                    let ctx_inner = ctx_thread.clone();
                    if analyzer
                        .expand_file_to_target_size(&item.filepath, pat, |cur, tot| {
                            let _ = tx_inner.send(ExpansionMsg::BytesProgress {
                                current_bytes: cur,
                                total_bytes: tot,
                            });
                            ctx_inner.request_repaint();
                        })
                        .is_ok()
                    {
                        ok += 1;
                    } else {
                        err += 1;
                    }
                } else {
                    err += 1;
                }
            }
            let _ = tx.send(ExpansionMsg::Finished {
                success_count: ok,
                error_count: err,
            });
            ctx_thread.request_repaint();
        });
    }

    pub fn try_deselect_all_patterns(&mut self) {
        self.patterns_manually_overridden = true;
        let mut new_set = HashSet::new();
        new_set.insert(PATTERN_SEQUENCE[0]);
        self.apply_pattern_selection_change(new_set);
    }

    pub fn try_toggle_pattern(&mut self, pattern: PatternType, checked: bool) {
        let mut new_set = self.selected_patterns.clone();
        if checked {
            new_set.insert(pattern);
        } else {
            if new_set.len() <= 1 {
                return; // Mindestens 1 Muster muss ausgewählt bleiben
            }
            new_set.remove(&pattern);
        }
        self.patterns_manually_overridden = true;
        self.apply_pattern_selection_change(new_set);
    }

    fn apply_pattern_selection_change(&mut self, new_set: HashSet<PatternType>) {
        if self.test_state == TestState::Paused {
            let removed_completed: Vec<String> = self
                .completed_patterns
                .iter()
                .filter(|code| {
                    PatternType::from_code(code).is_some_and(|p| !new_set.contains(&p))
                })
                .cloned()
                .collect();

            if !removed_completed.is_empty() {
                let removed_names: Vec<String> = removed_completed
                    .iter()
                    .filter_map(|c| PatternType::from_code(c).map(|p| p.display_name().to_string()))
                    .collect();
                let new_completed: Vec<String> = self
                    .completed_patterns
                    .iter()
                    .filter(|c| !removed_completed.contains(c))
                    .cloned()
                    .collect();
                self.dialog = Some(ActiveDialog::PatternRemovalConfirm {
                    removed_names,
                    new_selected: new_set,
                    new_completed,
                });
                return;
            }
        }

        self.selected_patterns = new_set;
        self.push_pattern_update_if_paused();
    }

    pub fn push_pattern_update_if_paused(&mut self) {
        if self.test_state != TestState::Paused {
            return;
        }
        let ordered = self.ordered_selected_patterns();
        if let Some(ref ctrl) = self.engine_control {
            ctrl.update_patterns_while_paused(ordered, self.completed_patterns.clone());
        } else if let Some(ref mut session) = self.paused_session {
            session.selected_patterns = ordered.iter().map(|p| p.as_code().to_string()).collect();
            session.completed_patterns = self.completed_patterns.clone();
            let sm = SessionManager::new(&session.target_path);
            let _ = sm.save(session);
        }
    }

    pub fn reset_progress_display(&mut self) {
        self.test_percent = 0.0;
        self.phase_percent = 0.0;
        self.file_percent = 0.0;
        self.eta_text = "--".to_string();
        self.pattern_text = "--".to_string();
        self.phase_text = "--".to_string();
        self.file_text = "--".to_string();
        self.speed_text = "--".to_string();
    }

    fn poll_channels(&mut self, ctx: &Context) {
        // 1. Startup-Scan Ergebnis
        if let Some(rx) = &self.scan_rx {
            match rx.try_recv() {
                Ok(found) => {
                    self.scanning = false;
                    self.scan_rx = None;
                    self.status_message = "Bereit".to_string();
                    self.handle_scan_result(found);
                }
                Err(TryRecvError::Disconnected) => {
                    self.scanning = false;
                    self.scan_rx = None;
                    self.status_message = "Bereit".to_string();
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
            }
        }

        // 2. Engine-Events
        let mut engine_events = Vec::new();
        let mut engine_disconnected = false;
        if let Some(rx) = &self.engine_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => engine_events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        engine_disconnected = true;
                        break;
                    }
                }
            }
        }
        for ev in engine_events {
            self.apply_engine_event(ev);
        }
        if engine_disconnected && self.engine_rx.is_some() {
            self.teardown_engine_channel();
            if self.test_state == TestState::Running {
                self.test_state = TestState::Idle;
                self.status_message = "Bereit".to_string();
            }
        } else if self.engine_rx.is_some() && self.test_state == TestState::Running {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // 3. File-Expansion Events
        let mut exp_events = Vec::new();
        if let Some(rx) = &self.expansion_rx {
            while let Ok(msg) = rx.try_recv() {
                exp_events.push(msg);
            }
        }
        for msg in exp_events {
            match msg {
                ExpansionMsg::FileProgress {
                    current_file,
                    total_files,
                    filename,
                } => {
                    if let Some(ActiveDialog::FileExpansion {
                        filename: f,
                        current_file: cf,
                        total_files: tf,
                        file_percent,
                        ..
                    }) = &mut self.dialog
                    {
                        *f = filename;
                        *cf = current_file;
                        *tf = total_files;
                        *file_percent = 0.0;
                    }
                }
                ExpansionMsg::BytesProgress {
                    current_bytes,
                    total_bytes,
                } => {
                    if let Some(ActiveDialog::FileExpansion { file_percent, .. }) = &mut self.dialog
                    {
                        *file_percent = if total_bytes > 0 {
                            (current_bytes as f32 / total_bytes as f32) * 100.0
                        } else {
                            100.0
                        };
                    }
                }
                ExpansionMsg::Finished {
                    success_count,
                    error_count,
                    ..
                } => {
                    self.expansion_rx = None;
                    if let Some(ActiveDialog::FileExpansion {
                        done,
                        success_count: sc,
                        error_count: ec,
                        file_percent,
                        ..
                    }) = &mut self.dialog
                    {
                        *done = true;
                        *sc = success_count;
                        *ec = error_count;
                        *file_percent = 100.0;
                    }
                    self.add_log(
                        if error_count == 0 {
                            LogLevel::Success
                        } else {
                            LogLevel::Warning
                        },
                        format!("{success_count} Dateien vergrößert ({error_count} Fehler)"),
                    );
                }
            }
        }
        if self.expansion_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // 4. Fake-Kapazitäts-Probe Events
        let mut probe_events = Vec::new();
        if let Some(rx) = &self.probe_rx {
            while let Ok(msg) = rx.try_recv() {
                probe_events.push(msg);
            }
        }
        for msg in probe_events {
            match msg {
                ProbeMsg::Progress(p) => {
                    if let Some(ActiveDialog::Probe(ref mut st)) = self.dialog {
                        st.phase = p.phase;
                        st.percent = if p.total_blocks > 0 {
                            (p.blocks_done as f32 / p.total_blocks as f32) * 100.0
                        } else {
                            0.0
                        };
                        st.speed_text = format_speed_mbps(p.speed_mbps);
                    }
                }
                ProbeMsg::Finished(res) => {
                    self.probe_rx = None;
                    self.probe_cancel = None;
                    if let Some(ActiveDialog::Probe(ref mut st)) = self.dialog {
                        st.running = false;
                        match res {
                            Ok(r) => {
                                st.percent = 100.0;
                                st.result = Some(r);
                            }
                            Err(e) => st.error = Some(e),
                        }
                    }
                }
            }
        }
        if self.probe_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn teardown_engine_channel(&mut self) {
        self.engine_rx = None;
        self.engine_control = None;
        if let Some(handle) = self.engine_handle.take() {
            let _ = handle.join();
        }
        self.refresh_path_stats();
    }

    fn handle_scan_result(&mut self, found: Vec<ScannedSession>) {
        if found.is_empty() {
            self.dialog = Some(ActiveDialog::DriveSelection {
                drives: self.available_drives.clone(),
                selected: self.target_path.clone(),
                selected_volume: VolumeInfo::unknown(),
                cached_selected: String::new(),
            });
        } else if found.len() == 1 {
            self.handle_single_scanned_session(found.into_iter().next().unwrap());
        } else {
            self.dialog = Some(ActiveDialog::MultiSessionSelection {
                sessions: found,
                selected_index: 0,
                new_drive: false,
            });
        }
    }

    pub fn handle_single_scanned_session(&mut self, item: ScannedSession) {
        match item {
            ScannedSession::ActiveSession { path, .. } => {
                let sm = SessionManager::new(&path);
                if let Ok(session) = sm.load() {
                    self.target_path = path.to_string_lossy().to_string();
                    self.refresh_path_stats();
                    self.dialog = Some(ActiveDialog::SessionRestore { session });
                }
            }
            ScannedSession::OrphanedFiles { path, .. } => {
                self.target_path = path.to_string_lossy().to_string();
                self.refresh_path_stats();
                let file_size_bytes = self.file_size_mb * 1024 * 1024;
                self.open_file_recovery_dialog(&path, file_size_bytes, false);
            }
        }
    }

    fn apply_engine_event(&mut self, ev: TestEvent) {
        match ev {
            TestEvent::StateChanged { state } => {
                self.test_state = state;
            }
            TestEvent::StatusChanged { message } => {
                self.status_message = message;
            }
            TestEvent::PatternChanged {
                index,
                total,
                display_name,
                ..
            } => {
                self.pattern_text = format!("{}/{total} ({display_name})", index + 1);
            }
            TestEvent::PatternCompleted {
                completed_patterns, ..
            } => {
                self.completed_patterns = completed_patterns;
            }
            TestEvent::PhaseChanged { display_name, .. } => {
                self.phase_text = display_name;
                self.phase_percent = 0.0;
            }
            TestEvent::FileChanged {
                index,
                total,
                filename,
            } => {
                self.file_text = format!("{}/{total} ({filename})", index + 1);
            }
            TestEvent::Progress {
                test_percent,
                phase_percent,
                file_percent,
                speed_mbps,
                eta_seconds,
                ..
            } => {
                self.test_percent = test_percent as f32;
                self.phase_percent = phase_percent as f32;
                self.file_percent = file_percent as f32;
                self.speed_text = format_speed_mbps(speed_mbps);
                self.eta_text = if speed_mbps > 0.0 {
                    format_duration(eta_seconds)
                } else {
                    "--".to_string()
                };
            }
            TestEvent::Log { entry } => {
                self.logs.push(entry);
                if self.logs.len() > MAX_LOG_ENTRIES {
                    let overflow = self.logs.len() - MAX_LOG_ENTRIES;
                    self.logs.drain(0..overflow);
                }
            }
            TestEvent::ErrorOccurred { error } => {
                self.errors.push(DisplayError {
                    filename: error.file.unwrap_or_else(|| "Unbekannt".to_string()),
                    pattern: error.pattern,
                    phase: if error.phase == "write" {
                        "Schreiben".to_string()
                    } else {
                        "Verifizierung".to_string()
                    },
                    details: error.message,
                });
            }
            TestEvent::SessionUpdated { session_path } => {
                self.session_label = format!("Session: {}", session_path.display());
            }
            TestEvent::HealthSnapshot { stage, snapshot } => {
                if stage == "start" {
                    self.health_start = Some(snapshot);
                } else {
                    self.health_end = Some(snapshot);
                }
            }
            TestEvent::Completed { summary } => {
                self.teardown_engine_channel();
                self.test_state = TestState::Idle;
                self.session_label.clear();
                self.status_message = "Bereit".to_string();
                self.resume_mode = false;
                self.dialog = Some(ActiveDialog::Completion { summary: *summary });
            }
            TestEvent::Stopped {
                session_path,
                message,
            } => {
                self.teardown_engine_channel();
                self.test_state = TestState::Idle;
                self.status_message = message;
                self.session_label = format!("Session: {}", session_path.display());
            }
            TestEvent::Failed { message } => {
                self.teardown_engine_channel();
                self.test_state = TestState::Idle;
                self.status_message = "Fehler".to_string();
                self.dialog = Some(ActiveDialog::Message {
                    title: "Test fehlgeschlagen".to_string(),
                    body: message,
                    is_error: true,
                });
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        if self.dialog.is_some() {
            return;
        }
        let ctrl_s = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        let ctrl_p = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::P));
        let ctrl_l = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::L));
        let ctrl_q = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Q));
        let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));

        if ctrl_s && matches!(self.test_state, TestState::Idle | TestState::Paused) {
            self.handle_start_or_resume(ctx);
        }
        if ctrl_p && self.test_state == TestState::Running {
            self.handle_pause();
        }
        if ctrl_l {
            self.logs.clear();
        }
        if ctrl_q {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if esc && matches!(self.test_state, TestState::Running | TestState::Paused) {
            self.dialog = Some(ActiveDialog::StopConfirmation);
        }
    }
}

impl eframe::App for DiskTestApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // Fenster-Schließen abfangen, solange ein Test läuft
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && self.test_state == TestState::Running
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(ActiveDialog::CloseWhileRunning);
        }

        self.poll_channels(ctx);
        self.handle_shortcuts(ctx);

        crate::ui_main::render_main_ui(self, ctx);
        crate::dialogs::render_active_dialog(self, ctx);
    }
}

fn apply_theme(ctx: &Context, mode: ThemeMode) {
    let pref = match mode {
        ThemeMode::System => ThemePreference::System,
        ThemeMode::Light => ThemePreference::Light,
        ThemeMode::Dark => ThemePreference::Dark,
    };
    ctx.set_theme(pref);
}
