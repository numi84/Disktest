use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;

use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::disk_info::{
    format_bytes, format_duration, get_disk_space, get_volume_info, FAT32_MAX_FILE_SIZE_BYTES,
};
use crate::error::{DiskTestError, Result};
use crate::file_manager::FileManager;
use crate::health::{query_drive_health, DriveHealthSnapshot, HealthDelta};
use crate::logger::{DiskTestLogger, LogEntry, LogLevel};
use crate::patterns::{detect_pattern_from_sample, PatternGenerator, PatternType, PATTERN_SEQUENCE};
use crate::platform::{
    flush_file_cache, get_sector_size, is_critical_drive_error, is_disk_full_error,
    open_read_direct_or_buffered, open_write_direct_or_buffered, AlignedBuffer,
};
use crate::session::{SessionData, SessionManager};

/// Standard-Chunk-Größe: 32 MiB.
pub const DEFAULT_CHUNK_SIZE: usize = 32 * 1024 * 1024;
/// Warn-Schwelle für langsame Chunks (Sekunden).
pub const IO_TIMEOUT_WARNING_SECS: f64 = 30.0;
/// Fenstergröße für den gleitenden Geschwindigkeits-Durchschnitt.
pub const SPEED_WINDOW: usize = 10;

/// Zustand der Test-Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestState {
    Idle,
    Running,
    Paused,
    Stopping,
    Completed,
    Error,
}

/// Konfiguration für einen Test-Durchlauf.
#[derive(Debug, Clone)]
pub struct TestConfig {
    pub target_path: PathBuf,
    pub file_size_bytes: u64,
    pub total_size_bytes: u64,
    pub chunk_size: usize,
    pub selected_patterns: Vec<PatternType>,
    pub resume_session: Option<SessionData>,
    pub log_dir: Option<PathBuf>,
    pub use_direct_io: bool,
    /// Double-Buffering / Producer-Consumer-Pipelining aktivieren.
    pub use_pipelining: bool,
    /// Manuelle Warn-Schwelle für langsame Chunks in Sekunden (`None` = adaptiv).
    pub io_timeout_warning_secs: Option<f64>,
}

impl TestConfig {
    pub fn new(
        target_path: impl Into<PathBuf>,
        file_size_bytes: u64,
        total_size_bytes: u64,
    ) -> Self {
        Self {
            target_path: target_path.into(),
            file_size_bytes,
            total_size_bytes,
            chunk_size: DEFAULT_CHUNK_SIZE,
            selected_patterns: PATTERN_SEQUENCE.to_vec(),
            resume_session: None,
            log_dir: None,
            use_direct_io: true,
            use_pipelining: true,
            io_timeout_warning_secs: None,
        }
    }
}

/// Zusammenfassung nach Test-Abschluss.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestSummary {
    pub elapsed_seconds: f64,
    pub error_count: usize,
    pub bytes_processed: u64,
    pub avg_speed_mbps: f64,
    pub log_path: PathBuf,
    #[serde(default)]
    pub health_before: Option<DriveHealthSnapshot>,
    #[serde(default)]
    pub health_after: Option<DriveHealthSnapshot>,
    #[serde(default)]
    pub health_delta: Option<HealthDelta>,
}

/// Details zu einem Fehlerereignis während des Tests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorEvent {
    pub file: Option<String>,
    pub pattern: String,
    pub phase: String,
    pub chunk: Option<usize>,
    pub offset: Option<usize>,
    pub expected: Option<u8>,
    pub actual: Option<u8>,
    pub message: String,
    pub critical: bool,
}

/// Events, die von der `TestEngine` an CLI oder GUI gesendet werden.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TestEvent {
    StateChanged {
        state: TestState,
    },
    StatusChanged {
        message: String,
    },
    PatternChanged {
        index: usize,
        total: usize,
        code: String,
        display_name: String,
    },
    PatternCompleted {
        code: String,
        completed_patterns: Vec<String>,
    },
    PhaseChanged {
        phase: String,
        display_name: String,
    },
    FileChanged {
        index: usize,
        total: usize,
        filename: String,
    },
    Progress {
        bytes_processed: u64,
        total_bytes: u64,
        test_percent: f64,
        phase_percent: f64,
        file_percent: f64,
        speed_mbps: f64,
        eta_seconds: f64,
    },
    Log {
        entry: LogEntry,
    },
    ErrorOccurred {
        error: ErrorEvent,
    },
    SessionUpdated {
        session_path: PathBuf,
    },
    HealthSnapshot {
        stage: String,
        snapshot: DriveHealthSnapshot,
    },
    Completed {
        summary: Box<TestSummary>,
    },
    Stopped {
        session_path: PathBuf,
        message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug)]
struct ControlState {
    pause_requested: bool,
    pause_after_file: bool,
    stop_requested: bool,
    state: TestState,
    updated_selected_patterns: Option<Vec<PatternType>>,
    updated_completed_patterns: Option<Vec<String>>,
}

/// Thread-sicheres Steuerungshandle für eine laufende `TestEngine`.
#[derive(Debug, Clone)]
pub struct EngineControl {
    inner: Arc<(Mutex<ControlState>, Condvar)>,
}

impl EngineControl {
    fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(ControlState {
                    pause_requested: false,
                    pause_after_file: false,
                    stop_requested: false,
                    state: TestState::Idle,
                    updated_selected_patterns: None,
                    updated_completed_patterns: None,
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn state(&self) -> TestState {
        self.inner.0.lock().unwrap().state
    }

    fn set_state(&self, state: TestState) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        st.state = state;
        cvar.notify_all();
    }

    pub fn pause(&self) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        if st.state == TestState::Running {
            st.pause_requested = true;
            cvar.notify_all();
        }
    }

    pub fn pause_after_file(&self) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        if st.state == TestState::Running {
            st.pause_after_file = true;
            cvar.notify_all();
        }
    }

    pub fn resume(&self) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        st.pause_requested = false;
        st.pause_after_file = false;
        cvar.notify_all();
    }

    pub fn stop(&self) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        st.stop_requested = true;
        st.pause_requested = false;
        st.pause_after_file = false;
        if st.state == TestState::Running || st.state == TestState::Paused {
            st.state = TestState::Stopping;
        }
        cvar.notify_all();
    }

    /// Aktualisiert die ausgewählten (und optional abgeschlossenen) Muster während einer Pause.
    pub fn update_patterns_while_paused(
        &self,
        selected: Vec<PatternType>,
        completed: Vec<String>,
    ) {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        st.updated_selected_patterns = Some(selected);
        st.updated_completed_patterns = Some(completed);
        cvar.notify_all();
    }

    fn is_stop_requested(&self) -> bool {
        self.inner.0.lock().unwrap().stop_requested
    }

    fn is_pause_requested(&self) -> bool {
        self.inner.0.lock().unwrap().pause_requested
    }

    fn is_pause_after_file(&self) -> bool {
        self.inner.0.lock().unwrap().pause_after_file
    }

    fn take_pattern_update(&self) -> Option<(Vec<PatternType>, Vec<String>)> {
        let mut st = self.inner.0.lock().unwrap();
        if let Some(sel) = st.updated_selected_patterns.take() {
            let comp = st.updated_completed_patterns.take().unwrap_or_default();
            Some((sel, comp))
        } else {
            None
        }
    }

    /// Blockiert solange pausiert und nicht gestoppt. Gibt `true` zurück, wenn Stop angefordert wurde.
    fn wait_while_paused(&self) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap();
        while (st.pause_requested || st.pause_after_file) && !st.stop_requested {
            st = cvar.wait(st).unwrap();
        }
        st.stop_requested
    }
}

/// Kern-Test-Engine für nicht-destruktive Festplattentests.
pub struct TestEngine {
    config: TestConfig,
    control: EngineControl,
    file_manager: FileManager,
    session_manager: SessionManager,
    logger: DiskTestLogger,
    selected_patterns: Vec<PatternType>,
    chunk_size: usize,
    chunks_per_file: usize,
    effective_file_size: u64,
    speed_samples: VecDeque<(usize, f64)>,
    total_bytes: u64,
    bytes_processed: u64,
    error_count: usize,
    base_elapsed_secs: f64,
    run_start: Instant,
    initial_resume_pattern: Option<String>,
    initial_resume_phase: Option<String>,
    initial_resume_file: usize,
}

impl TestEngine {
    /// Erstellt eine neue `TestEngine` samt zugehörigem `EngineControl`.
    pub fn new(config: TestConfig) -> Result<(Self, EngineControl)> {
        if config.chunk_size == 0 {
            return Err(DiskTestError::InvalidConfig(
                "Chunk-Größe muss größer als 0 sein.".to_string(),
            ));
        }

        let file_size_bytes = config.file_size_bytes;
        let chunks_per_file = (file_size_bytes / config.chunk_size as u64) as usize;
        if chunks_per_file == 0 {
            return Err(DiskTestError::InvalidConfig(format!(
                "Dateigröße ({file_size_bytes} Bytes) muss mindestens eine Chunk-Größe ({} Bytes) sein.",
                config.chunk_size
            )));
        }
        let effective_file_size = chunks_per_file as u64 * config.chunk_size as u64;

        // FAT32-Dateigrößengrenze (4 GiB - 1 Byte) vorab prüfen
        let volume = get_volume_info(&config.target_path);
        if volume.is_fat32() && effective_file_size > FAT32_MAX_FILE_SIZE_BYTES {
            return Err(DiskTestError::InvalidConfig(format!(
                "FAT32 unterstützt keine Dateien >= 4 GB (gewählt: {}). Bitte Dateigröße auf <= 2048 MB reduzieren.",
                format_bytes(effective_file_size)
            )));
        }

        let file_count_hint = if let Some(ref s) = config.resume_session {
            s.file_count
        } else {
            ((config.total_size_bytes / file_size_bytes).max(1)) as usize
        };

        let file_manager = FileManager::new(&config.target_path, file_size_bytes, Some(file_count_hint))?;
        let session_manager = SessionManager::new(&config.target_path);

        let log_dir = config
            .log_dir
            .clone()
            .unwrap_or_else(|| config.target_path.clone());
        let logger = DiskTestLogger::new(&log_dir)?;

        let selected_patterns = if config.selected_patterns.is_empty() {
            PATTERN_SEQUENCE.to_vec()
        } else {
            config.selected_patterns.clone()
        };

        // Speicherplatz-Prüfung bei neuen Tests
        if config.resume_session.is_none() {
            let space = get_disk_space(&config.target_path)?;
            let existing = file_manager.get_existing_files_size();
            let available = space.free_bytes.saturating_add(existing);
            let file_count = file_manager.calculate_file_count(config.total_size_bytes)?;
            let required = file_count as u64 * effective_file_size;
            if required > available {
                return Err(DiskTestError::InsufficientSpace {
                    requested: crate::disk_info::format_bytes(required),
                    available: crate::disk_info::format_bytes(available),
                });
            }
        }

        let control = EngineControl::new();
        let engine = Self {
            config,
            control: control.clone(),
            file_manager,
            session_manager,
            logger,
            selected_patterns,
            chunk_size: 0, // wird gleich gesetzt
            chunks_per_file,
            effective_file_size,
            speed_samples: VecDeque::with_capacity(SPEED_WINDOW),
            total_bytes: 0,
            bytes_processed: 0,
            error_count: 0,
            base_elapsed_secs: 0.0,
            run_start: Instant::now(),
            initial_resume_pattern: None,
            initial_resume_phase: None,
            initial_resume_file: 0,
        };
        let mut engine = engine;
        engine.chunk_size = engine.config.chunk_size;
        Ok((engine, control))
    }

    pub fn log_path(&self) -> &Path {
        self.logger.log_path()
    }

    pub fn session_path(&self) -> &Path {
        self.session_manager.session_path()
    }

    /// Führt den kompletten Testablauf synchron im aktuellen Thread aus.
    pub fn run<F>(mut self, mut on_event: F) -> Result<TestSummary>
    where
        F: FnMut(TestEvent),
    {
        self.run_start = Instant::now();
        self.control.set_state(TestState::Running);
        on_event(TestEvent::StateChanged {
            state: TestState::Running,
        });

        self.emit_log(&mut on_event, LogLevel::Info, "Test-Engine gestartet");
        self.logger.section("DiskTest gestartet");

        // Optionaler Health-Snapshot vor Testbeginn (z. B. NVMe SMART Log)
        let health_before = query_drive_health(&self.config.target_path);
        if let Some(ref snap) = health_before {
            self.emit_log(
                &mut on_event,
                LogLevel::Info,
                format!("Health (Start): {}", snap.summary_line()),
            );
            on_event(TestEvent::HealthSnapshot {
                stage: "start".to_string(),
                snapshot: snap.clone(),
            });
        }

        // Session erstellen oder wiederherstellen
        let mut session = match self.init_session(&mut on_event) {
            Ok(s) => s,
            Err(e) => {
                self.control.set_state(TestState::Error);
                let msg = format!("Fehler beim Initialisieren der Session: {e}");
                self.logger.error(&msg);
                on_event(TestEvent::StateChanged {
                    state: TestState::Error,
                });
                on_event(TestEvent::Failed { message: msg });
                return Err(e);
            }
        };

        // Zwei sektor-ausgerichtete Buffer einmalig allokieren und wiederverwenden
        let sector_size = get_sector_size(&self.config.target_path) as usize;
        let align = sector_size.max(4096);
        let buf_a = match AlignedBuffer::new(self.chunk_size, align) {
            Ok(b) => b,
            Err(e) => {
                let err = DiskTestError::Io(e);
                let msg = format!("Fehler beim Allokieren des Schreib-Buffers: {err}");
                self.control.set_state(TestState::Error);
                self.logger.error(&msg);
                on_event(TestEvent::StateChanged {
                    state: TestState::Error,
                });
                on_event(TestEvent::Failed { message: msg });
                return Err(err);
            }
        };
        let buf_b = match AlignedBuffer::new(self.chunk_size, align) {
            Ok(b) => b,
            Err(e) => {
                let err = DiskTestError::Io(e);
                let msg = format!("Fehler beim Allokieren des Lese-Buffers: {err}");
                self.control.set_state(TestState::Error);
                self.logger.error(&msg);
                on_event(TestEvent::StateChanged {
                    state: TestState::Error,
                });
                on_event(TestEvent::Failed { message: msg });
                return Err(err);
            }
        };
        let mut buf_a_slot = Some(buf_a);
        let mut buf_b_slot = Some(buf_b);

        on_event(TestEvent::SessionUpdated {
            session_path: self.session_manager.session_path().to_path_buf(),
        });

        let mut aborted_by_stop = false;
        let mut fatal_error: Option<DiskTestError> = None;

        // Hauptschleife über ausgewählte Muster: wählt stets das erste noch nicht abgeschlossene
        // Muster, damit Pattern-Änderungen während einer Pause keinen Index verschieben.
        loop {
            self.apply_pattern_update(&mut session, &mut on_event);

            let Some((pattern_pos, pattern_type)) = self
                .selected_patterns
                .iter()
                .copied()
                .enumerate()
                .find(|(_, pt)| {
                    !session
                        .completed_patterns
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(pt.as_code()))
                })
            else {
                break;
            };

            session.current_pattern_name = pattern_type.as_code().to_string();
            session.current_pattern_index = pattern_pos;
            on_event(TestEvent::PatternChanged {
                index: pattern_pos,
                total: self.selected_patterns.len(),
                code: pattern_type.as_code().to_string(),
                display_name: pattern_type.display_name().to_string(),
            });

            self.logger.separator();
            self.emit_log(
                &mut on_event,
                LogLevel::Info,
                format!(
                    "Starte Muster {}/{}: {}",
                    pattern_pos + 1,
                    self.selected_patterns.len(),
                    pattern_type.display_name()
                ),
            );

            let seed = if pattern_type == PatternType::Random {
                Some(session.random_seed)
            } else {
                None
            };
            let mut gen = PatternGenerator::new(pattern_type, seed);

            // Schreib-Phase (überspringen, falls Resume direkt in Verify-Phase für dieses Pattern startet)
            let resume_in_verify = self
                .initial_resume_pattern
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(pattern_type.as_code()))
                && self.initial_resume_phase.as_deref() == Some("verify");

            if !resume_in_verify {
                let mut write_buf = buf_a_slot.take().unwrap();
                let mut spare_buf = buf_b_slot.take().unwrap();
                let outcome = self.run_write_phase(
                    &mut session,
                    pattern_type,
                    &mut gen,
                    &mut write_buf,
                    &mut spare_buf,
                    &mut on_event,
                );
                buf_a_slot = Some(write_buf);
                buf_b_slot = Some(spare_buf);
                match outcome {
                    PhaseOutcome::Continue | PhaseOutcome::ContinueWithError => {}
                    PhaseOutcome::Stopped => {
                        aborted_by_stop = true;
                        break;
                    }
                    PhaseOutcome::Fatal(err) => {
                        fatal_error = Some(err);
                        break;
                    }
                }
            }

            // Verifikations-Phase
            gen.reset();
            let mut expected_buf = buf_a_slot.take().unwrap();
            let mut read_buf = buf_b_slot.take().unwrap();
            let verify_outcome = self.run_verify_phase(
                &mut session,
                pattern_type,
                &mut gen,
                &mut expected_buf,
                &mut read_buf,
                &mut on_event,
            );
            buf_a_slot = Some(expected_buf);
            buf_b_slot = Some(read_buf);
            match verify_outcome {
                PhaseOutcome::Continue | PhaseOutcome::ContinueWithError => {}
                PhaseOutcome::Stopped => {
                    aborted_by_stop = true;
                    break;
                }
                PhaseOutcome::Fatal(err) => {
                    fatal_error = Some(err);
                    break;
                }
            }

            // Pattern abgeschlossen
            if !session
                .completed_patterns
                .iter()
                .any(|c| c.eq_ignore_ascii_case(pattern_type.as_code()))
            {
                session
                    .completed_patterns
                    .push(pattern_type.as_code().to_string());
            }
            on_event(TestEvent::PatternCompleted {
                code: pattern_type.as_code().to_string(),
                completed_patterns: session.completed_patterns.clone(),
            });
            session.current_file_index = 0;
            session.current_chunk_index = 0;
            session.current_phase = "write".to_string();
        }

        if let Some(err) = fatal_error {
            self.save_session(&mut session, &mut on_event);
            self.control.set_state(TestState::Error);
            on_event(TestEvent::StateChanged {
                state: TestState::Error,
            });
            on_event(TestEvent::Failed {
                message: err.to_string(),
            });
            return Err(err);
        }

        let elapsed = self.base_elapsed_secs + self.run_start.elapsed().as_secs_f64();
        let avg_speed = self.calculate_speed_mbps();

        if aborted_by_stop {
            self.save_session(&mut session, &mut on_event);
            self.control.set_state(TestState::Idle);
            on_event(TestEvent::StateChanged {
                state: TestState::Idle,
            });
            on_event(TestEvent::Stopped {
                session_path: self.session_manager.session_path().to_path_buf(),
                message: "Test gestoppt - Session gespeichert".to_string(),
            });
            return Ok(TestSummary {
                elapsed_seconds: elapsed,
                error_count: self.error_count,
                bytes_processed: self.bytes_processed,
                avg_speed_mbps: avg_speed,
                log_path: self.logger.log_path().to_path_buf(),
                health_before,
                health_after: None,
                health_delta: None,
            });
        }

        // Optionaler Health-Snapshot nach Testende
        let health_after = query_drive_health(&self.config.target_path);
        let health_delta = match (health_before.clone(), health_after.clone()) {
            (Some(b), Some(a)) => Some(HealthDelta::compute(b, a)),
            _ => None,
        };
        if let Some(ref snap) = health_after {
            self.emit_log(
                &mut on_event,
                LogLevel::Info,
                format!("Health (Ende):  {}", snap.summary_line()),
            );
            on_event(TestEvent::HealthSnapshot {
                stage: "end".to_string(),
                snapshot: snap.clone(),
            });
            if snap.temperature_celsius.is_some_and(|t| t >= 75) {
                self.emit_log(
                    &mut on_event,
                    LogLevel::Warning,
                    format!(
                        "Hohe Laufwerkstemperatur am Testende: {} °C",
                        snap.temperature_celsius.unwrap_or_default()
                    ),
                );
            }
        }
        if let Some(ref delta) = health_delta {
            if delta.new_media_errors > 0 {
                self.emit_log(
                    &mut on_event,
                    LogLevel::Warning,
                    format!(
                        "ACHTUNG: {} neue Media-Integrity-Errors während des Tests!",
                        delta.new_media_errors
                    ),
                );
            }
        }

        // Erfolgreich abgeschlossen
        self.control.set_state(TestState::Completed);
        session.current_file_index = session.file_count;
        session.current_chunk_index = 0;
        self.bytes_processed = self.total_bytes;

        on_event(TestEvent::Progress {
            bytes_processed: self.total_bytes,
            total_bytes: self.total_bytes,
            test_percent: 100.0,
            phase_percent: 100.0,
            file_percent: 100.0,
            speed_mbps: avg_speed,
            eta_seconds: 0.0,
        });

        self.logger.section("Test abgeschlossen");
        self.emit_log(
            &mut on_event,
            LogLevel::Success,
            format!("Test abgeschlossen - Dauer: {}", format_duration(elapsed)),
        );
        self.emit_log(
            &mut on_event,
            LogLevel::Info,
            format!("Fehler: {}", self.error_count),
        );

        let _ = self.session_manager.delete();
        let summary = TestSummary {
            elapsed_seconds: elapsed,
            error_count: self.error_count,
            bytes_processed: self.bytes_processed,
            avg_speed_mbps: avg_speed,
            log_path: self.logger.log_path().to_path_buf(),
            health_before,
            health_after,
            health_delta,
        };
        on_event(TestEvent::StateChanged {
            state: TestState::Completed,
        });
        on_event(TestEvent::Completed {
            summary: Box::new(summary.clone()),
        });
        self.control.set_state(TestState::Idle);
        Ok(summary)
    }

    fn init_session<F>(&mut self, on_event: &mut F) -> Result<SessionData>
    where
        F: FnMut(TestEvent),
    {
        if let Some(mut session) = self.config.resume_session.take() {
            session.normalize_legacy_fields();
            session.chunk_size = Some(self.chunk_size);
            self.initial_resume_pattern = Some(session.current_pattern_name.clone());
            self.initial_resume_phase = Some(session.current_phase.clone());
            self.initial_resume_file = session.current_file_index;
            self.base_elapsed_secs = session.elapsed_seconds;
            self.error_count = session.errors.len();

            if !self.config.selected_patterns.is_empty() {
                session.selected_patterns = self
                    .config
                    .selected_patterns
                    .iter()
                    .map(|p| p.as_code().to_string())
                    .collect();
                self.selected_patterns = self.config.selected_patterns.clone();
            } else {
                self.selected_patterns = session.parsed_selected_patterns();
            }

            let file_count = session.file_count;
            self.total_bytes = self
                .effective_file_size
                .saturating_mul(file_count as u64)
                .saturating_mul(2)
                .saturating_mul(self.selected_patterns.len() as u64);
            self.bytes_processed = self.calculate_processed_bytes(&session);

            let pct = session.get_progress_percentage();
            self.emit_log(
                on_event,
                LogLevel::Info,
                format!("Session wiederhergestellt (Fortschritt: {pct:.1}%)"),
            );
            self.validate_first_file_on_resume(&session, on_event);
            Ok(session)
        } else {
            let file_count = self
                .file_manager
                .calculate_file_count(self.config.total_size_bytes)?;
            let seed: u64 = rand::thread_rng().gen();
            let file_size_gb = self.effective_file_size as f64 / (1024.0 * 1024.0 * 1024.0);
            let total_size_gb = self.config.total_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);

            let mut session = SessionData::new(
                self.config.target_path.to_string_lossy().to_string(),
                file_size_gb,
                total_size_gb,
                file_count,
                self.selected_patterns.clone(),
                seed,
            );
            session.chunk_size = Some(self.chunk_size);

            self.total_bytes = self
                .effective_file_size
                .saturating_mul(file_count as u64)
                .saturating_mul(2)
                .saturating_mul(self.selected_patterns.len() as u64);
            self.bytes_processed = 0;
            self.error_count = 0;

            self.emit_log(
                on_event,
                LogLevel::Info,
                format!("Zielpfad: {}", self.config.target_path.display()),
            );
            self.emit_log(
                on_event,
                LogLevel::Info,
                format!(
                    "Konfiguration: {file_count} Dateien à {} (Chunk: {})",
                    crate::disk_info::format_bytes(self.effective_file_size),
                    crate::disk_info::format_bytes(self.chunk_size as u64)
                ),
            );
            self.emit_log(
                on_event,
                LogLevel::Info,
                format!("Random-Seed: {seed}"),
            );
            Ok(session)
        }
    }

    fn validate_first_file_on_resume<F>(&mut self, session: &SessionData, on_event: &mut F)
    where
        F: FnMut(TestEvent),
    {
        let Ok(first_file) = self.file_manager.get_file_path(0) else {
            return;
        };
        if !first_file.exists() {
            return;
        }
        let Ok(mut f) = File::open(&first_file) else {
            return;
        };
        let mut sample = [0u8; 4096];
        let Ok(n) = f.read(&mut sample) else {
            return;
        };
        if n < 64 {
            return;
        }
        let Some(expected_pattern) = PatternType::from_code(&session.current_pattern_name) else {
            return;
        };
        let seed = if expected_pattern == PatternType::Random {
            Some(session.random_seed)
        } else {
            None
        };
        let mut gen = PatternGenerator::new(expected_pattern, seed);
        let expected = gen.generate_chunk(n);
        if &sample[..n] == expected.as_slice() {
            self.emit_log(
                on_event,
                LogLevel::Info,
                "Pattern-Generator Validierung erfolgreich",
            );
        } else if let Some(detected) = detect_pattern_from_sample(&sample[..n]) {
            self.emit_log(
                on_event,
                LogLevel::Warning,
                format!(
                    "Pattern-Mismatch: Session erwartet {}, Datei enthält {}",
                    expected_pattern.display_name(),
                    detected.display_name()
                ),
            );
        }
    }

    fn run_write_phase<F>(
        &mut self,
        session: &mut SessionData,
        pattern_type: PatternType,
        gen: &mut PatternGenerator,
        write_buf: &mut AlignedBuffer,
        spare_buf: &mut AlignedBuffer,
        on_event: &mut F,
    ) -> PhaseOutcome
    where
        F: FnMut(TestEvent),
    {
        session.current_phase = "write".to_string();
        on_event(TestEvent::PhaseChanged {
            phase: "write".to_string(),
            display_name: "Schreiben".to_string(),
        });
        self.logger.info("Phase: Schreiben");

        let is_resume_phase = self
            .initial_resume_pattern
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(pattern_type.as_code()))
            && self.initial_resume_phase.as_deref() == Some("write");

        let file_count = session.file_count;
        for file_idx in 0..file_count {
            let already_skipped_by_resume = is_resume_phase && file_idx < self.initial_resume_file;
            if already_skipped_by_resume {
                gen.skip_bytes(self.effective_file_size);
                continue;
            }

            if session
                .file_patterns
                .get(&file_idx)
                .is_some_and(|p| p.eq_ignore_ascii_case(pattern_type.as_code()))
            {
                self.emit_log(
                    on_event,
                    LogLevel::Info,
                    format!(
                        "Datei {} bereits vorhanden mit {} - überspringe",
                        file_idx + 1,
                        pattern_type.as_code()
                    ),
                );
                gen.skip_bytes(self.effective_file_size);
                self.bytes_processed = self.bytes_processed.saturating_add(self.effective_file_size);
                continue;
            }

            session.current_file_index = file_idx;
            let filepath = match self.file_manager.get_file_path(file_idx) {
                Ok(p) => p,
                Err(e) => return PhaseOutcome::Fatal(e),
            };
            let filename = filepath
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            on_event(TestEvent::FileChanged {
                index: file_idx,
                total: file_count,
                filename: filename.clone(),
            });
            on_event(TestEvent::StatusChanged {
                message: format!("Schreibe Datei {}/{file_count} ({filename})", file_idx + 1),
            });

            match self.write_file(
                session,
                pattern_type,
                &filepath,
                gen,
                write_buf,
                spare_buf,
                on_event,
            ) {
                PhaseOutcome::Continue => {
                    session
                        .file_patterns
                        .insert(file_idx, pattern_type.as_code().to_string());
                }
                PhaseOutcome::ContinueWithError => {
                    session.current_chunk_index = 0;
                }
                other => return other,
            }

            if self.control.is_pause_after_file() {
                session.current_file_index = file_idx + 1;
                session.current_chunk_index = 0;
                if self.handle_pause(session, "Pausiert nach Datei", on_event) {
                    return PhaseOutcome::Stopped;
                }
            }
        }

        // Nach dem ersten Durchlauf Resume-Marker zurücksetzen
        self.initial_resume_pattern = None;
        self.initial_resume_phase = None;
        self.initial_resume_file = 0;
        session.current_file_index = 0;
        session.current_chunk_index = 0;
        PhaseOutcome::Continue
    }

    fn run_verify_phase<F>(
        &mut self,
        session: &mut SessionData,
        pattern_type: PatternType,
        gen: &mut PatternGenerator,
        expected_buf: &mut AlignedBuffer,
        read_buf: &mut AlignedBuffer,
        on_event: &mut F,
    ) -> PhaseOutcome
    where
        F: FnMut(TestEvent),
    {
        session.current_phase = "verify".to_string();
        on_event(TestEvent::PhaseChanged {
            phase: "verify".to_string(),
            display_name: "Verifizieren".to_string(),
        });
        self.logger.info("Phase: Verifizieren");

        let is_resume_phase = self
            .initial_resume_pattern
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(pattern_type.as_code()))
            && self.initial_resume_phase.as_deref() == Some("verify");

        let file_count = session.file_count;
        for file_idx in 0..file_count {
            if is_resume_phase && file_idx < self.initial_resume_file {
                gen.skip_bytes(self.effective_file_size);
                continue;
            }

            session.current_file_index = file_idx;
            let filepath = match self.file_manager.get_file_path(file_idx) {
                Ok(p) => p,
                Err(e) => return PhaseOutcome::Fatal(e),
            };
            let filename = filepath
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            on_event(TestEvent::FileChanged {
                index: file_idx,
                total: file_count,
                filename: filename.clone(),
            });
            on_event(TestEvent::StatusChanged {
                message: format!("Verifiziere Datei {}/{file_count} ({filename})", file_idx + 1),
            });

            match self.verify_file(
                session,
                pattern_type,
                &filepath,
                gen,
                expected_buf,
                read_buf,
                on_event,
            ) {
                PhaseOutcome::Continue => {}
                PhaseOutcome::ContinueWithError => {
                    session.current_chunk_index = 0;
                }
                other => return other,
            }

            if self.control.is_pause_after_file() {
                session.current_file_index = file_idx + 1;
                session.current_chunk_index = 0;
                if self.handle_pause(session, "Pausiert nach Datei", on_event) {
                    return PhaseOutcome::Stopped;
                }
            }
        }

        self.initial_resume_pattern = None;
        self.initial_resume_phase = None;
        self.initial_resume_file = 0;
        session.current_file_index = 0;
        session.current_chunk_index = 0;
        PhaseOutcome::Continue
    }

    #[allow(clippy::too_many_arguments)]
    fn write_file<F>(
        &mut self,
        session: &mut SessionData,
        pattern_type: PatternType,
        filepath: &Path,
        gen: &mut PatternGenerator,
        write_buf: &mut AlignedBuffer,
        spare_buf: &mut AlignedBuffer,
        on_event: &mut F,
    ) -> PhaseOutcome
    where
        F: FnMut(TestEvent),
    {
        let filename = filepath
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let start_chunk = session.current_chunk_index.min(self.chunks_per_file);
        let start_offset = start_chunk as u64 * self.chunk_size as u64;
        if start_chunk > 0 {
            gen.skip_bytes(start_offset);
            self.emit_log(
                on_event,
                LogLevel::Info,
                format!(
                    "{filename} - Fortsetzen ab Chunk {start_chunk}/{}",
                    self.chunks_per_file
                ),
            );
        }

        let mut chunks_consumed = start_chunk;
        let truncate = start_chunk == 0;
        let file_res = open_write_direct_or_buffered(
            filepath,
            self.config.use_direct_io,
            truncate,
            self.chunk_size,
            start_offset,
        )
        .and_then(|(mut f, used_direct)| {
            if start_chunk > 0 {
                f.set_len(start_offset)?;
                f.seek(SeekFrom::Start(start_offset))?;
            }
            Ok((f, used_direct))
        });

        let (mut file, _used_direct_io) = match file_res {
            Ok(pair) => pair,
            Err(e) => {
                let outcome =
                    self.handle_io_error(session, pattern_type, "write", &filename, e, on_event);
                if matches!(outcome, PhaseOutcome::ContinueWithError) {
                    let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                    let remaining_bytes = remaining_chunks as u64 * self.chunk_size as u64;
                    gen.skip_bytes(remaining_bytes);
                    self.bytes_processed = self.bytes_processed.saturating_add(remaining_bytes);
                    session.current_chunk_index = 0;
                }
                return outcome;
            }
        };

        let remaining = self.chunks_per_file.saturating_sub(start_chunk);
        if self.config.use_pipelining && remaining >= 2 {
            // Double-Buffering: Producer-Thread generiert Chunk N+1 während Main-Thread Chunk N schreibt
            let mut gen_clone = gen.clone();
            let (filled_tx, filled_rx) = mpsc::sync_channel::<AlignedBuffer>(1);
            let (free_tx, free_rx) = mpsc::sync_channel::<AlignedBuffer>(2);
            let dummy_a = AlignedBuffer::new(1, 4096).expect("dummy buffer");
            let dummy_b = AlignedBuffer::new(1, 4096).expect("dummy buffer");
            let owned_a = std::mem::replace(write_buf, dummy_a);
            let owned_b = std::mem::replace(spare_buf, dummy_b);
            let pool: Mutex<Vec<AlignedBuffer>> = Mutex::new(Vec::with_capacity(2));
            let _ = free_tx.send(owned_a);
            let _ = free_tx.send(owned_b);

            let chunks_total = self.chunks_per_file;
            let mut early_outcome: Option<PhaseOutcome> = None;

            std::thread::scope(|s| {
                let pool_ref = &pool;
                let producer = s.spawn(move || {
                    for _ in start_chunk..chunks_total {
                        let Ok(mut buf) = free_rx.recv() else {
                            break;
                        };
                        gen_clone.fill_chunk(&mut buf);
                        if let Err(err) = filled_tx.send(buf) {
                            pool_ref.lock().unwrap().push(err.0);
                            break;
                        }
                    }
                    while let Ok(buf) = free_rx.try_recv() {
                        pool_ref.lock().unwrap().push(buf);
                    }
                });

                for chunk_idx in start_chunk..chunks_total {
                    let Ok(buf) = filled_rx.recv() else {
                        break;
                    };
                    let chunk_start = Instant::now();
                    if let Err(e) = file.write_all(&buf) {
                        pool.lock().unwrap().push(buf);
                        chunks_consumed = chunk_idx + 1;
                        let outcome = self.handle_io_error(
                            session,
                            pattern_type,
                            "write",
                            &filename,
                            e,
                            on_event,
                        );
                        if matches!(outcome, PhaseOutcome::ContinueWithError) {
                            let rem = self.chunks_per_file.saturating_sub(chunks_consumed);
                            self.bytes_processed = self
                                .bytes_processed
                                .saturating_add((rem as u64 + 1) * self.chunk_size as u64);
                            session.current_chunk_index = 0;
                        }
                        early_outcome = Some(outcome);
                        break;
                    }
                    let chunk_elapsed = chunk_start.elapsed().as_secs_f64();
                    let _ = free_tx.send(buf);

                    chunks_consumed = chunk_idx + 1;
                    self.bytes_processed =
                        self.bytes_processed.saturating_add(self.chunk_size as u64);
                    self.record_speed(self.chunk_size, chunk_elapsed);
                    session.current_chunk_index = chunk_idx + 1;

                    let timeout = self.effective_io_timeout_secs();
                    if chunk_elapsed > timeout {
                        self.emit_log(
                            on_event,
                            LogLevel::Warning,
                            format!(
                                "{filename} - Langsamer Schreibvorgang: Chunk {chunk_idx} dauerte {chunk_elapsed:.1}s (Schwelle: {timeout:.0}s)"
                            ),
                        );
                    }

                    self.emit_progress(session, chunk_idx + 1, on_event);

                    if self.control.is_stop_requested() {
                        early_outcome = Some(PhaseOutcome::Stopped);
                        break;
                    }
                    if self.control.is_pause_requested()
                        && self.handle_pause(session, "Pausiert", on_event)
                    {
                        early_outcome = Some(PhaseOutcome::Stopped);
                        break;
                    }
                }

                drop(free_tx);
                while let Ok(buf) = filled_rx.try_recv() {
                    pool.lock().unwrap().push(buf);
                }
                drop(filled_rx);
                let _ = producer.join();
            });

            let mut recovered = pool.into_inner().unwrap();
            if let Some(b) = recovered.pop() {
                *write_buf = b;
            }
            if let Some(b) = recovered.pop() {
                *spare_buf = b;
            }
            if write_buf.len() != self.chunk_size {
                if let Ok(b) = AlignedBuffer::new(self.chunk_size, 4096) {
                    *write_buf = b;
                }
            }
            if spare_buf.len() != self.chunk_size {
                if let Ok(b) = AlignedBuffer::new(self.chunk_size, 4096) {
                    *spare_buf = b;
                }
            }

            let consumed_delta = chunks_consumed.saturating_sub(start_chunk);
            gen.skip_bytes(consumed_delta as u64 * self.chunk_size as u64);

            if let Some(outcome) = early_outcome {
                if matches!(outcome, PhaseOutcome::ContinueWithError) {
                    let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                    gen.skip_bytes(remaining_chunks as u64 * self.chunk_size as u64);
                }
                return outcome;
            }
        } else {
            for chunk_idx in start_chunk..self.chunks_per_file {
                let chunk_start = Instant::now();
                gen.fill_chunk(write_buf);
                chunks_consumed = chunk_idx + 1;
                if let Err(e) = file.write_all(write_buf) {
                    let outcome = self.handle_io_error(
                        session,
                        pattern_type,
                        "write",
                        &filename,
                        e,
                        on_event,
                    );
                    if matches!(outcome, PhaseOutcome::ContinueWithError) {
                        let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                        let remaining_bytes = remaining_chunks as u64 * self.chunk_size as u64;
                        gen.skip_bytes(remaining_bytes);
                        self.bytes_processed = self
                            .bytes_processed
                            .saturating_add((remaining_chunks as u64 + 1) * self.chunk_size as u64);
                        session.current_chunk_index = 0;
                    }
                    return outcome;
                }
                let chunk_elapsed = chunk_start.elapsed().as_secs_f64();

                self.bytes_processed = self.bytes_processed.saturating_add(self.chunk_size as u64);
                self.record_speed(self.chunk_size, chunk_elapsed);
                session.current_chunk_index = chunk_idx + 1;

                let timeout = self.effective_io_timeout_secs();
                if chunk_elapsed > timeout {
                    self.emit_log(
                        on_event,
                        LogLevel::Warning,
                        format!(
                            "{filename} - Langsamer Schreibvorgang: Chunk {chunk_idx} dauerte {chunk_elapsed:.1}s (Schwelle: {timeout:.0}s)"
                        ),
                    );
                }

                self.emit_progress(session, chunk_idx + 1, on_event);

                if self.control.is_stop_requested() {
                    return PhaseOutcome::Stopped;
                }
                if self.control.is_pause_requested()
                    && self.handle_pause(session, "Pausiert", on_event)
                {
                    return PhaseOutcome::Stopped;
                }
            }
        }

        if let Err(e) = file.sync_all() {
            let outcome =
                self.handle_io_error(session, pattern_type, "write", &filename, e, on_event);
            if matches!(outcome, PhaseOutcome::ContinueWithError) {
                session.current_chunk_index = 0;
            }
            return outcome;
        }

        self.emit_log(on_event, LogLevel::Success, format!("{filename} - Schreiben OK"));
        session.current_chunk_index = 0;
        PhaseOutcome::Continue
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_file<F>(
        &mut self,
        session: &mut SessionData,
        pattern_type: PatternType,
        filepath: &Path,
        gen: &mut PatternGenerator,
        expected_buf: &mut AlignedBuffer,
        read_buf: &mut AlignedBuffer,
        on_event: &mut F,
    ) -> PhaseOutcome
    where
        F: FnMut(TestEvent),
    {
        let filename = filepath
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let start_chunk = session.current_chunk_index.min(self.chunks_per_file);
        let start_offset = start_chunk as u64 * self.chunk_size as u64;
        if start_chunk > 0 {
            gen.skip_bytes(start_offset);
            self.emit_log(
                on_event,
                LogLevel::Info,
                format!(
                    "{filename} - Fortsetzen ab Chunk {start_chunk}/{}",
                    self.chunks_per_file
                ),
            );
        }

        let mut chunks_consumed = start_chunk;
        let mut file_errors = 0usize;

        // Cache-Flush vor Verifikation um echte Disk-Daten zu lesen
        let direct_likely = self.config.use_direct_io
            && (self.chunk_size as u64).is_multiple_of(get_sector_size(filepath) as u64)
            && start_offset.is_multiple_of(get_sector_size(filepath) as u64);
        flush_file_cache(filepath, direct_likely);

        let (mut file, used_direct_io) = match open_read_direct_or_buffered(
            filepath,
            self.config.use_direct_io,
            self.chunk_size,
            start_offset,
        ) {
            Ok(pair) => pair,
            Err(e) => {
                let outcome =
                    self.handle_io_error(session, pattern_type, "verify", &filename, e, on_event);
                if matches!(outcome, PhaseOutcome::ContinueWithError) {
                    let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                    let remaining_bytes = remaining_chunks as u64 * self.chunk_size as u64;
                    gen.skip_bytes(remaining_bytes);
                    self.bytes_processed = self.bytes_processed.saturating_add(remaining_bytes);
                    session.current_chunk_index = 0;
                }
                return outcome;
            }
        };

        if self.config.use_direct_io && !used_direct_io {
            self.emit_log(
                on_event,
                LogLevel::Warning,
                format!("{filename} - Direct I/O nicht verfügbar, nutze Standard-I/O"),
            );
        }

        if start_chunk > 0 {
            if let Err(e) = file.seek(SeekFrom::Start(start_offset)) {
                let outcome =
                    self.handle_io_error(session, pattern_type, "verify", &filename, e, on_event);
                if matches!(outcome, PhaseOutcome::ContinueWithError) {
                    let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                    let remaining_bytes = remaining_chunks as u64 * self.chunk_size as u64;
                    gen.skip_bytes(remaining_bytes);
                    self.bytes_processed = self.bytes_processed.saturating_add(remaining_bytes);
                    session.current_chunk_index = 0;
                }
                return outcome;
            }
        }

        let remaining = self.chunks_per_file.saturating_sub(start_chunk);
        if self.config.use_pipelining && remaining >= 2 {
            // Double-Buffering: Reader-Thread liest Chunk N+1 während Main-Thread Chunk N prüft
            let (filled_tx, filled_rx) =
                mpsc::sync_channel::<std::result::Result<(AlignedBuffer, f64), (AlignedBuffer, io::Error)>>(1);
            let (free_tx, free_rx) = mpsc::sync_channel::<AlignedBuffer>(2);
            let pool: Mutex<Vec<AlignedBuffer>> = Mutex::new(Vec::with_capacity(2));
            let dummy = AlignedBuffer::new(1, 4096).expect("dummy buffer");
            let owned_read = std::mem::replace(read_buf, dummy);
            let _ = free_tx.send(owned_read);
            if let Ok(extra) = AlignedBuffer::new(self.chunk_size, 4096) {
                let _ = free_tx.send(extra);
            }

            let chunks_total = self.chunks_per_file;
            let mut early_outcome: Option<PhaseOutcome> = None;

            std::thread::scope(|s| {
                let pool_ref = &pool;
                let reader = s.spawn(move || {
                    for _ in start_chunk..chunks_total {
                        let Ok(mut buf) = free_rx.recv() else {
                            break;
                        };
                        let t0 = Instant::now();
                        match file.read_exact(&mut buf) {
                            Ok(()) => {
                                let elapsed = t0.elapsed().as_secs_f64();
                                if let Err(err) = filled_tx.send(Ok((buf, elapsed))) {
                                    if let Ok((b, _)) = err.0 {
                                        pool_ref.lock().unwrap().push(b);
                                    }
                                    break;
                                }
                            }
                            Err(io_err) => {
                                let _ = filled_tx.send(Err((buf, io_err)));
                                break;
                            }
                        }
                    }
                    while let Ok(buf) = free_rx.try_recv() {
                        pool_ref.lock().unwrap().push(buf);
                    }
                });

                for chunk_idx in start_chunk..chunks_total {
                    gen.fill_chunk(expected_buf);
                    chunks_consumed = chunk_idx + 1;

                    let recv_res = match filled_rx.recv() {
                        Ok(r) => r,
                        Err(_) => break,
                    };
                    let (buf, chunk_elapsed) = match recv_res {
                        Ok(pair) => pair,
                        Err((buf, e)) => {
                            pool.lock().unwrap().push(buf);
                            let outcome = self.handle_io_error(
                                session,
                                pattern_type,
                                "verify",
                                &filename,
                                e,
                                on_event,
                            );
                            if matches!(outcome, PhaseOutcome::ContinueWithError) {
                                let rem = self.chunks_per_file.saturating_sub(chunks_consumed);
                                gen.skip_bytes(rem as u64 * self.chunk_size as u64);
                                self.bytes_processed = self
                                    .bytes_processed
                                    .saturating_add((rem as u64 + 1) * self.chunk_size as u64);
                                session.current_chunk_index = 0;
                            }
                            early_outcome = Some(outcome);
                            break;
                        }
                    };

                    if **expected_buf != *buf {
                        let first_diff = expected_buf
                            .iter()
                            .zip(buf.iter())
                            .position(|(e, a)| e != a);
                        let (exp_b, act_b, msg) = if let Some(pos) = first_diff {
                            let abs_offset =
                                chunk_idx as u64 * self.chunk_size as u64 + pos as u64;
                            let e = expected_buf[pos];
                            let a = buf[pos];
                            (
                                Some(e),
                                Some(a),
                                format!(
                                    "Chunk {chunk_idx}, Offset {pos} (Datei-Offset: 0x{abs_offset:X}) - Erwartet: 0x{e:02X}, Gelesen: 0x{a:02X}"
                                ),
                            )
                        } else {
                            (
                                None,
                                None,
                                format!("Chunk {chunk_idx} - Daten stimmen nicht überein"),
                            )
                        };

                        self.error_count += 1;
                        file_errors += 1;
                        session.add_error(&filename, pattern_type.as_code(), "verify", &msg);
                        self.logger
                            .error(format!("{filename} - Verifikation fehlgeschlagen: {msg}"));
                        on_event(TestEvent::ErrorOccurred {
                            error: ErrorEvent {
                                file: Some(filename.clone()),
                                pattern: pattern_type.as_code().to_string(),
                                phase: "verify".to_string(),
                                chunk: Some(chunk_idx),
                                offset: first_diff,
                                expected: exp_b,
                                actual: act_b,
                                message: msg,
                                critical: false,
                            },
                        });
                    }

                    let _ = free_tx.send(buf);
                    self.bytes_processed =
                        self.bytes_processed.saturating_add(self.chunk_size as u64);
                    self.record_speed(self.chunk_size, chunk_elapsed);
                    session.current_chunk_index = chunk_idx + 1;

                    let timeout = self.effective_io_timeout_secs();
                    if chunk_elapsed > timeout {
                        self.emit_log(
                            on_event,
                            LogLevel::Warning,
                            format!(
                                "{filename} - Langsamer Lesevorgang: Chunk {chunk_idx} dauerte {chunk_elapsed:.1}s (Schwelle: {timeout:.0}s)"
                            ),
                        );
                    }

                    self.emit_progress(session, chunk_idx + 1, on_event);

                    if self.control.is_stop_requested() {
                        early_outcome = Some(PhaseOutcome::Stopped);
                        break;
                    }
                    if self.control.is_pause_requested()
                        && self.handle_pause(session, "Pausiert", on_event)
                    {
                        early_outcome = Some(PhaseOutcome::Stopped);
                        break;
                    }
                }

                drop(free_tx);
                while let Ok(res) = filled_rx.try_recv() {
                    let b = match res {
                        Ok((b, _)) => b,
                        Err((b, _)) => b,
                    };
                    pool.lock().unwrap().push(b);
                }
                drop(filled_rx);
                let _ = reader.join();
            });

            let mut recovered = pool.into_inner().unwrap();
            if let Some(b) = recovered.pop() {
                *read_buf = b;
            }
            if read_buf.len() != self.chunk_size {
                if let Ok(b) = AlignedBuffer::new(self.chunk_size, 4096) {
                    *read_buf = b;
                }
            }

            if let Some(outcome) = early_outcome {
                return outcome;
            }
        } else {
            for chunk_idx in start_chunk..self.chunks_per_file {
                let chunk_start = Instant::now();
                gen.fill_chunk(expected_buf);
                chunks_consumed = chunk_idx + 1;

                if let Err(e) = file.read_exact(read_buf) {
                    let outcome = self.handle_io_error(
                        session,
                        pattern_type,
                        "verify",
                        &filename,
                        e,
                        on_event,
                    );
                    if matches!(outcome, PhaseOutcome::ContinueWithError) {
                        let remaining_chunks = self.chunks_per_file.saturating_sub(chunks_consumed);
                        let remaining_bytes = remaining_chunks as u64 * self.chunk_size as u64;
                        gen.skip_bytes(remaining_bytes);
                        self.bytes_processed = self
                            .bytes_processed
                            .saturating_add((remaining_chunks as u64 + 1) * self.chunk_size as u64);
                        session.current_chunk_index = 0;
                    }
                    return outcome;
                }
                let chunk_elapsed = chunk_start.elapsed().as_secs_f64();

                if **expected_buf != **read_buf {
                    let first_diff = expected_buf
                        .iter()
                        .zip(read_buf.iter())
                        .position(|(e, a)| e != a);
                    let (exp_b, act_b, msg) = if let Some(pos) = first_diff {
                        let abs_offset = chunk_idx as u64 * self.chunk_size as u64 + pos as u64;
                        let e = expected_buf[pos];
                        let a = read_buf[pos];
                        (
                            Some(e),
                            Some(a),
                            format!(
                                "Chunk {chunk_idx}, Offset {pos} (Datei-Offset: 0x{abs_offset:X}) - Erwartet: 0x{e:02X}, Gelesen: 0x{a:02X}"
                            ),
                        )
                    } else {
                        (
                            None,
                            None,
                            format!("Chunk {chunk_idx} - Daten stimmen nicht überein"),
                        )
                    };

                    self.error_count += 1;
                    file_errors += 1;
                    session.add_error(&filename, pattern_type.as_code(), "verify", &msg);
                    self.logger
                        .error(format!("{filename} - Verifikation fehlgeschlagen: {msg}"));
                    on_event(TestEvent::ErrorOccurred {
                        error: ErrorEvent {
                            file: Some(filename.clone()),
                            pattern: pattern_type.as_code().to_string(),
                            phase: "verify".to_string(),
                            chunk: Some(chunk_idx),
                            offset: first_diff,
                            expected: exp_b,
                            actual: act_b,
                            message: msg,
                            critical: false,
                        },
                    });
                }

                self.bytes_processed = self.bytes_processed.saturating_add(self.chunk_size as u64);
                self.record_speed(self.chunk_size, chunk_elapsed);
                session.current_chunk_index = chunk_idx + 1;

                let timeout = self.effective_io_timeout_secs();
                if chunk_elapsed > timeout {
                    self.emit_log(
                        on_event,
                        LogLevel::Warning,
                        format!(
                            "{filename} - Langsamer Lesevorgang: Chunk {chunk_idx} dauerte {chunk_elapsed:.1}s (Schwelle: {timeout:.0}s)"
                        ),
                    );
                }

                self.emit_progress(session, chunk_idx + 1, on_event);

                if self.control.is_stop_requested() {
                    return PhaseOutcome::Stopped;
                }
                if self.control.is_pause_requested()
                    && self.handle_pause(session, "Pausiert", on_event)
                {
                    return PhaseOutcome::Stopped;
                }
            }
        }

        session.current_chunk_index = 0;
        if file_errors == 0 {
            self.emit_log(
                on_event,
                LogLevel::Success,
                format!("{filename} - Verifizierung OK"),
            );
            PhaseOutcome::Continue
        } else {
            self.emit_log(
                on_event,
                LogLevel::Error,
                format!("{filename} - Verifizierung FEHLGESCHLAGEN ({file_errors} Fehler)"),
            );
            PhaseOutcome::ContinueWithError
        }
    }

    fn handle_io_error<F>(
        &mut self,
        session: &mut SessionData,
        pattern_type: PatternType,
        phase: &str,
        filename: &str,
        err: io::Error,
        on_event: &mut F,
    ) -> PhaseOutcome
    where
        F: FnMut(TestEvent),
    {
        self.error_count += 1;

        if is_disk_full_error(&err) {
            let msg = "Laufwerk voll - kein Speicherplatz mehr verfügbar".to_string();
            session.add_error(filename, pattern_type.as_code(), phase, &msg);
            self.logger.error(format!("LAUFWERK VOLL ({filename}): {err}"));
            on_event(TestEvent::ErrorOccurred {
                error: ErrorEvent {
                    file: Some(filename.to_string()),
                    pattern: pattern_type.as_code().to_string(),
                    phase: phase.to_string(),
                    chunk: None,
                    offset: None,
                    expected: None,
                    actual: None,
                    message: msg.clone(),
                    critical: true,
                },
            });
            return PhaseOutcome::Fatal(DiskTestError::DiskFull(msg));
        }

        if is_critical_drive_error(&err) {
            let msg = format!("Kritischer Laufwerksfehler: {err}");
            session.add_error(filename, pattern_type.as_code(), phase, &msg);
            self.logger.error(format!("KRITISCHER LAUFWERKSFEHLER ({filename}): {err}"));
            on_event(TestEvent::ErrorOccurred {
                error: ErrorEvent {
                    file: Some(filename.to_string()),
                    pattern: pattern_type.as_code().to_string(),
                    phase: phase.to_string(),
                    chunk: None,
                    offset: None,
                    expected: None,
                    actual: None,
                    message: msg.clone(),
                    critical: true,
                },
            });
            return PhaseOutcome::Fatal(DiskTestError::DriveError(msg));
        }

        let phase_label = if phase == "write" {
            "Schreibfehler"
        } else {
            "Lesefehler"
        };
        let msg = format!("{phase_label}: {err}");
        session.add_error(filename, pattern_type.as_code(), phase, &msg);
        self.logger.error(format!("{filename} - {msg}"));
        on_event(TestEvent::ErrorOccurred {
            error: ErrorEvent {
                file: Some(filename.to_string()),
                pattern: pattern_type.as_code().to_string(),
                phase: phase.to_string(),
                chunk: None,
                offset: None,
                expected: None,
                actual: None,
                message: msg,
                critical: false,
            },
        });
        PhaseOutcome::ContinueWithError
    }

    fn handle_pause<F>(
        &mut self,
        session: &mut SessionData,
        status: &str,
        on_event: &mut F,
    ) -> bool
    where
        F: FnMut(TestEvent),
    {
        self.control.set_state(TestState::Paused);
        self.save_session(session, on_event);
        on_event(TestEvent::StateChanged {
            state: TestState::Paused,
        });
        on_event(TestEvent::StatusChanged {
            message: status.to_string(),
        });
        self.emit_log(on_event, LogLevel::Info, status);

        let stopped = self.control.wait_while_paused();
        if stopped {
            return true;
        }

        self.apply_pattern_update(session, on_event);
        self.control.set_state(TestState::Running);
        on_event(TestEvent::StateChanged {
            state: TestState::Running,
        });
        on_event(TestEvent::StatusChanged {
            message: "Fortgesetzt".to_string(),
        });
        self.emit_log(on_event, LogLevel::Info, "Test fortgesetzt");
        false
    }

    fn apply_pattern_update<F>(&mut self, session: &mut SessionData, on_event: &mut F)
    where
        F: FnMut(TestEvent),
    {
        if let Some((new_selected, new_completed)) = self.control.take_pattern_update() {
            if !new_selected.is_empty() {
                self.selected_patterns = new_selected.clone();
                session.selected_patterns = new_selected
                    .iter()
                    .map(|p| p.as_code().to_string())
                    .collect();
                session.completed_patterns = new_completed;
                self.total_bytes = self
                    .effective_file_size
                    .saturating_mul(session.file_count as u64)
                    .saturating_mul(2)
                    .saturating_mul(self.selected_patterns.len() as u64);
                self.bytes_processed = self.calculate_processed_bytes(session);
                self.save_session(session, on_event);
            }
        }
    }

    fn save_session<F>(&mut self, session: &mut SessionData, on_event: &mut F)
    where
        F: FnMut(TestEvent),
    {
        session.elapsed_seconds = self.base_elapsed_secs + self.run_start.elapsed().as_secs_f64();
        if let Err(e) = self.session_manager.save(session) {
            self.emit_log(
                on_event,
                LogLevel::Error,
                format!("Fehler beim Speichern der Session: {e}"),
            );
        } else {
            on_event(TestEvent::SessionUpdated {
                session_path: self.session_manager.session_path().to_path_buf(),
            });
        }
    }

    fn record_speed(&mut self, bytes: usize, elapsed_secs: f64) {
        if elapsed_secs > 0.0 {
            if self.speed_samples.len() >= SPEED_WINDOW {
                self.speed_samples.pop_front();
            }
            self.speed_samples.push_back((bytes, elapsed_secs));
        }
    }

    fn calculate_speed_mbps(&self) -> f64 {
        let total_bytes: u64 = self.speed_samples.iter().map(|(b, _)| *b as u64).sum();
        let total_time: f64 = self.speed_samples.iter().map(|(_, t)| *t).sum();
        if total_time <= 0.0 {
            return 0.0;
        }
        (total_bytes as f64 / (1024.0 * 1024.0)) / total_time
    }

    /// Berechnet die effektive Warn-Schwelle für langsame Chunks.
    ///
    /// Nutzt die konfigurierte Schwelle oder skaliert adaptiv mit Chunk-Größe und
    /// bisherigem Durchschnitt (verhindert Falsch-Warnungen auf USB-2.0-Sticks).
    fn effective_io_timeout_secs(&self) -> f64 {
        if let Some(explicit) = self.config.io_timeout_warning_secs {
            return explicit.max(1.0);
        }
        let chunk_mb = (self.chunk_size as f64 / (1024.0 * 1024.0)).max(1.0);
        let base = chunk_mb.max(IO_TIMEOUT_WARNING_SECS);
        if self.speed_samples.len() >= 3 {
            let avg_time: f64 = self.speed_samples.iter().map(|(_, t)| *t).sum::<f64>()
                / self.speed_samples.len() as f64;
            base.max(avg_time * 4.0).min(180.0)
        } else {
            base
        }
    }

    fn calculate_processed_bytes(&self, session: &SessionData) -> u64 {
        let bytes_per_phase = self.effective_file_size.saturating_mul(session.file_count as u64);
        let completed_bytes = (session.completed_patterns.len() as u64)
            .saturating_mul(bytes_per_phase)
            .saturating_mul(2);
        let current_phase_base = if session.current_phase == "verify" {
            bytes_per_phase
        } else {
            0
        };
        let files_bytes = (session.current_file_index as u64).saturating_mul(self.effective_file_size);
        let chunk_bytes = (session.current_chunk_index as u64).saturating_mul(self.chunk_size as u64);
        completed_bytes
            .saturating_add(current_phase_base)
            .saturating_add(files_bytes)
            .saturating_add(chunk_bytes)
    }

    fn emit_progress<F>(&self, session: &SessionData, chunks_done_in_file: usize, on_event: &mut F)
    where
        F: FnMut(TestEvent),
    {
        let speed_mbps = self.calculate_speed_mbps();
        let test_percent = if self.total_bytes > 0 {
            ((self.bytes_processed as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let bytes_per_phase = self.effective_file_size.saturating_mul(session.file_count as u64);
        let phase_bytes = (session.current_file_index as u64)
            .saturating_mul(self.effective_file_size)
            .saturating_add((chunks_done_in_file as u64).saturating_mul(self.chunk_size as u64));
        let phase_percent = if bytes_per_phase > 0 {
            ((phase_bytes as f64 / bytes_per_phase as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let file_percent = if self.chunks_per_file > 0 {
            ((chunks_done_in_file as f64 / self.chunks_per_file as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let remaining_bytes = self.total_bytes.saturating_sub(self.bytes_processed);
        let eta_seconds = if speed_mbps > 0.0 {
            (remaining_bytes as f64 / (1024.0 * 1024.0)) / speed_mbps
        } else {
            0.0
        };

        on_event(TestEvent::Progress {
            bytes_processed: self.bytes_processed,
            total_bytes: self.total_bytes,
            test_percent,
            phase_percent,
            file_percent,
            speed_mbps,
            eta_seconds,
        });
    }

    fn emit_log<F>(&mut self, on_event: &mut F, level: LogLevel, msg: impl Into<String>)
    where
        F: FnMut(TestEvent),
    {
        let entry = self.logger.log(level, msg);
        on_event(TestEvent::Log { entry });
    }
}

enum PhaseOutcome {
    Continue,
    ContinueWithError,
    Stopped,
    Fatal(DiskTestError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn test_full_write_verify_cycle_all_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 2; // 128 KB
        let total_size = file_size * 2; // 2 Dateien

        let mut cfg = TestConfig::new(dir.path(), file_size, total_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false; // Vermeidet Alignment-Abhängigkeit bei kleinen Testdateien
        cfg.selected_patterns = PATTERN_SEQUENCE.to_vec();

        let (engine, _ctrl) = TestEngine::new(cfg).unwrap();
        let mut events = Vec::new();
        let summary = engine.run(|e| events.push(e)).unwrap();

        assert_eq!(summary.error_count, 0);
        assert!(summary.log_path.exists());
        assert!(!SessionManager::new(dir.path()).exists());
        assert!(dir.path().join("disktest_001.dat").exists());
        assert!(dir.path().join("disktest_002.dat").exists());
        assert!(events.iter().any(|e| matches!(e, TestEvent::Completed { .. })));
    }

    #[test]
    fn test_detects_single_byte_corruption_with_exact_offset() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 2;

        // Schreibe zuerst korrektes Pattern und manipuliere 1 Byte vor Verifikation über Resume
        let target_file = dir.path().join("disktest_001.dat");
        let mut data = vec![0xAAu8; file_size as usize];
        let bad_offset = chunk_size + 123;
        data[bad_offset] = 0x55;
        fs::write(&target_file, &data).unwrap();

        let mut session = SessionData::new(
            dir.path().to_string_lossy(),
            file_size as f64 / (1024.0 * 1024.0 * 1024.0),
            file_size as f64 / (1024.0 * 1024.0 * 1024.0),
            1,
            vec![PatternType::AltAa],
            0,
        );
        session.current_phase = "verify".to_string();
        session.current_pattern_name = "AA".to_string();

        let mut cfg = TestConfig::new(dir.path(), file_size, file_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::AltAa];
        cfg.resume_session = Some(session);

        let (engine, _ctrl) = TestEngine::new(cfg).unwrap();
        let mut error_events = Vec::new();
        let summary = engine
            .run(|e| {
                if let TestEvent::ErrorOccurred { error } = e {
                    error_events.push(error);
                }
            })
            .unwrap();

        assert_eq!(summary.error_count, 1);
        assert_eq!(error_events.len(), 1);
        assert_eq!(error_events[0].chunk, Some(1));
        assert_eq!(error_events[0].offset, Some(123));
        assert_eq!(error_events[0].expected, Some(0xAA));
        assert_eq!(error_events[0].actual, Some(0x55));
    }

    #[test]
    fn test_stop_saves_session_and_resume_finishes_cleanly_with_random() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 4;
        let total_size = file_size * 2;

        let mut cfg = TestConfig::new(dir.path(), file_size, total_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::Zero, PatternType::Random];

        let (engine, ctrl) = TestEngine::new(cfg).unwrap();
        let ctrl_clone = ctrl.clone();
        let handle = thread::spawn(move || {
            let mut count = 0;
            engine.run(|e| {
                if matches!(e, TestEvent::Progress { .. }) {
                    count += 1;
                    if count == 2 {
                        ctrl_clone.stop();
                    }
                }
            })
        });

        let first_res = handle.join().unwrap().unwrap();
        assert_eq!(first_res.error_count, 0);

        let sm = SessionManager::new(dir.path());
        assert!(sm.exists());
        let saved = sm.load().unwrap();

        // Fortsetzen bis zum Ende
        let mut cfg2 = TestConfig::new(dir.path(), file_size, total_size);
        cfg2.chunk_size = chunk_size;
        cfg2.use_direct_io = false;
        cfg2.selected_patterns = saved.parsed_selected_patterns();
        cfg2.resume_session = Some(saved);

        let (engine2, _ctrl2) = TestEngine::new(cfg2).unwrap();
        let final_summary = engine2.run(|_| {}).unwrap();
        assert_eq!(final_summary.error_count, 0);
        assert!(!sm.exists());
    }

    #[test]
    fn test_pause_and_resume_mid_run() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 3;
        let total_size = file_size * 2;

        let mut cfg = TestConfig::new(dir.path(), file_size, total_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::One, PatternType::Random];

        let (engine, ctrl) = TestEngine::new(cfg).unwrap();
        let ctrl_thread = ctrl.clone();
        let handle = thread::spawn(move || {
            let mut paused_once = false;
            engine.run(|e| {
                if !paused_once && matches!(e, TestEvent::Progress { .. }) {
                    paused_once = true;
                    ctrl_thread.pause();
                }
            })
        });

        // Warte kurz bis Engine im Paused-State ist, dann fortsetzen
        for _ in 0..100 {
            if ctrl.state() == TestState::Paused {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ctrl.state(), TestState::Paused);
        ctrl.resume();

        let summary = handle.join().unwrap().unwrap();
        assert_eq!(summary.error_count, 0);
    }

    #[test]
    fn test_pattern_update_during_pause_does_not_skip_next_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 2;

        let mut cfg = TestConfig::new(dir.path(), file_size, file_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::Zero, PatternType::One, PatternType::AltAa];

        let (engine, ctrl) = TestEngine::new(cfg).unwrap();
        let ctrl_t = ctrl.clone();
        let handle = thread::spawn(move || {
            let mut started_patterns = Vec::new();
            let mut paused = false;
            let res = engine.run(|e| match e {
                TestEvent::PatternChanged { code, .. } => {
                    started_patterns.push(code);
                }
                TestEvent::Progress { .. } if !paused => {
                    paused = true;
                    ctrl_t.pause();
                }
                _ => {}
            });
            (res, started_patterns)
        });

        for _ in 0..100 {
            if ctrl.state() == TestState::Paused {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ctrl.state(), TestState::Paused);

        // Remove Zero and add Alt55 while paused: One and AltAa must NOT be skipped
        ctrl.update_patterns_while_paused(
            vec![PatternType::One, PatternType::AltAa, PatternType::Alt55],
            vec!["00".to_string()],
        );
        ctrl.resume();

        let (summary_res, started) = handle.join().unwrap();
        let summary = summary_res.unwrap();
        assert_eq!(summary.error_count, 0);
        assert!(started.contains(&"FF".to_string()), "started={started:?}");
        assert!(started.contains(&"AA".to_string()), "started={started:?}");
        assert!(started.contains(&"55".to_string()), "started={started:?}");
    }

    #[test]
    fn test_corrupted_file_logs_failure_not_ok() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64;
        let mut data = vec![0x55u8; chunk_size];
        data[10] = 0xAA;
        fs::write(dir.path().join("disktest_001.dat"), &data).unwrap();

        let mut session = SessionData::new(
            dir.path().to_string_lossy(),
            file_size as f64 / (1024.0 * 1024.0 * 1024.0),
            file_size as f64 / (1024.0 * 1024.0 * 1024.0),
            1,
            vec![PatternType::Alt55],
            0,
        );
        session.current_phase = "verify".to_string();
        session.current_pattern_name = "55".to_string();

        let mut cfg = TestConfig::new(dir.path(), file_size, file_size);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::Alt55];
        cfg.resume_session = Some(session);

        let (engine, _ctrl) = TestEngine::new(cfg).unwrap();
        let mut logs = Vec::new();
        let summary = engine
            .run(|e| {
                if let TestEvent::Log { entry } = e {
                    logs.push(entry.message);
                }
            })
            .unwrap();

        assert_eq!(summary.error_count, 1);
        assert!(!logs.iter().any(|m| m.contains("Verifizierung OK")));
        assert!(logs.iter().any(|m| m.contains("Verifizierung FEHLGESCHLAGEN")));
    }

    #[test]
    fn test_missing_file_during_random_verify_keeps_rng_synced() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 2;
        let seed = 987654321_u64;

        let mut gen = PatternGenerator::new(PatternType::Random, Some(seed));
        let f1 = gen.generate_chunk(file_size as usize);
        let f2 = gen.generate_chunk(file_size as usize);
        // Only write disktest_002.dat; disktest_001.dat is missing!
        let _ = f1;
        fs::write(dir.path().join("disktest_002.dat"), &f2).unwrap();

        let mut session = SessionData::new(
            dir.path().to_string_lossy(),
            file_size as f64 / (1024.0 * 1024.0 * 1024.0),
            (file_size * 2) as f64 / (1024.0 * 1024.0 * 1024.0),
            2,
            vec![PatternType::Random],
            seed,
        );
        session.current_phase = "verify".to_string();
        session.current_pattern_name = "RND".to_string();

        let mut cfg = TestConfig::new(dir.path(), file_size, file_size * 2);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.selected_patterns = vec![PatternType::Random];
        cfg.resume_session = Some(session);

        let (engine, _ctrl) = TestEngine::new(cfg).unwrap();
        let mut errors = Vec::new();
        let summary = engine
            .run(|e| {
                if let TestEvent::ErrorOccurred { error } = e {
                    errors.push(error);
                }
            })
            .unwrap();

        // Only the missing disktest_001.dat should error; disktest_002.dat must stay synced!
        assert_eq!(summary.error_count, 1);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file.as_deref(), Some("disktest_001.dat"));
    }

    #[test]
    fn test_adaptive_io_timeout_scales_for_slow_drives() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let mut cfg = TestConfig::new(dir.path(), chunk_size as u64, chunk_size as u64);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        let (mut engine, _) = TestEngine::new(cfg).unwrap();

        // Default base >= 30s
        assert!(engine.effective_io_timeout_secs() >= 30.0);

        // Simulate steady slow USB 2.0 stick: 12s per chunk -> threshold scales to 48s
        engine.record_speed(chunk_size, 12.0);
        engine.record_speed(chunk_size, 12.0);
        engine.record_speed(chunk_size, 12.0);
        assert!((engine.effective_io_timeout_secs() - 48.0).abs() < 0.01);

        // Explicit override takes priority
        engine.config.io_timeout_warning_secs = Some(15.0);
        assert_eq!(engine.effective_io_timeout_secs(), 15.0);
    }

    #[test]
    fn test_verify_pipelining_matches_non_pipelined_with_random() {
        let dir = tempfile::tempdir().unwrap();
        let chunk_size = 64 * 1024;
        let file_size = chunk_size as u64 * 4;
        let mut cfg = TestConfig::new(dir.path(), file_size, file_size * 2);
        cfg.chunk_size = chunk_size;
        cfg.use_direct_io = false;
        cfg.use_pipelining = true;
        cfg.selected_patterns = vec![PatternType::Random];

        let (engine, _) = TestEngine::new(cfg).unwrap();
        let summary = engine.run(|_| {}).unwrap();
        assert_eq!(summary.error_count, 0);
    }
}
