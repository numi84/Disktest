use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use disktest_core::{
    check_path_for_session, default_user_log_dir, format_bytes, format_duration,
    format_speed_mbps, get_disk_info_summary, get_disk_space, list_available_drives,
    scan_drives_for_sessions, AppSettings, FileAnalyzer, FileManager, PatternType, ScanDepth,
    ScannedSession, SessionManager, TestConfig, TestEngine, TestEvent, DEFAULT_CHUNK_SIZE,
    PATTERN_SEQUENCE,
};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

#[derive(Parser)]
#[command(
    name = "disktest",
    version,
    about = "Nicht-destruktive Festplattentests auf Dateisystem-Ebene (inspiriert von badblocks)",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Startet einen neuen Festplattentest (oder setzt eine Session mit --resume fort)
    Run {
        /// Zielverzeichnis / Laufwerk für Testdateien
        target_path: PathBuf,
        /// Zu testende Gesamtgröße in GB
        #[arg(long, conflicts_with = "whole_drive")]
        size_gb: Option<f64>,
        /// Nutzt den gesamten verfügbaren Speicher (inkl. vorhandener Testdateien)
        #[arg(long)]
        whole_drive: bool,
        /// Größe einer einzelnen Testdatei in MB (Standard: 1024)
        #[arg(long, default_value_t = 1024)]
        file_size_mb: u64,
        /// Chunk-Größe in MB (Standard: 32)
        #[arg(long, default_value_t = 32)]
        chunk_size_mb: usize,
        /// Komma-getrennte Testmuster (Standard bei neuem Test: 00,ff,aa,55,rnd)
        #[arg(long)]
        patterns: Option<String>,
        /// Eigenes Verzeichnis für Log-Dateien
        #[arg(long)]
        log_dir: Option<PathBuf>,
        /// Speichert Log-Dateien im Benutzerordner (~/DiskTest_Logs)
        #[arg(long)]
        log_in_userdir: bool,
        /// Deaktiviert Direct I/O (FILE_FLAG_NO_BUFFERING)
        #[arg(long)]
        no_direct_io: bool,
        /// Setzt eine vorhandene Session fort, falls vorhanden
        #[arg(long)]
        resume: bool,
        /// Überschreibt vorhandene Testdateien/Sessions ohne Rückfrage
        #[arg(long)]
        force: bool,
        /// Strukturierte NDJSON-Ausgabe statt Fortschrittsbalken
        #[arg(long)]
        json: bool,
    },

    /// Setzt eine unterbrochene Session fort
    Resume {
        /// Verzeichnis mit disktest_session.json
        target_path: PathBuf,
        /// Optionale Anpassung der Gesamtgröße in GB
        #[arg(long)]
        size_gb: Option<f64>,
        /// Optionale Chunk-Größe in MB (Standard: aus Session oder 32)
        #[arg(long)]
        chunk_size_mb: Option<usize>,
        /// Optionale Anpassung der Muster (z.B. 00,ff,aa,55,rnd)
        #[arg(long)]
        patterns: Option<String>,
        /// Überspringt automatisches Füllen fehlender Dateien (Lücken)
        #[arg(long)]
        no_fill_gaps: bool,
        /// Eigenes Verzeichnis für Log-Dateien
        #[arg(long)]
        log_dir: Option<PathBuf>,
        /// Speichert Log-Dateien im Benutzerordner (~/DiskTest_Logs)
        #[arg(long)]
        log_in_userdir: bool,
        /// Deaktiviert Direct I/O (FILE_FLAG_NO_BUFFERING)
        #[arg(long)]
        no_direct_io: bool,
        /// Strukturierte NDJSON-Ausgabe
        #[arg(long)]
        json: bool,
    },

    /// Analysiert vorhandene Testdateien, Muster und Lücken
    Analyze {
        /// Zielverzeichnis mit Testdateien
        target_path: PathBuf,
        /// Erwartete Dateigröße in MB (Standard: 1024)
        #[arg(long, default_value_t = 1024)]
        file_size_mb: u64,
        /// Chunk-Größe in MB (Standard: 32)
        #[arg(long, default_value_t = 32)]
        chunk_size_mb: usize,
        /// JSON-Ausgabe
        #[arg(long)]
        json: bool,
    },

    /// Rekonstruiert eine Session aus verwaisten Testdateien
    Recover {
        /// Zielverzeichnis mit verwaisten Testdateien
        target_path: PathBuf,
        /// Erwartete Dateigröße in MB (Standard: 1024)
        #[arg(long, default_value_t = 1024)]
        file_size_mb: u64,
        /// Gewünschte Gesamtgröße in GB (Standard: vorhandene Größe)
        #[arg(long)]
        size_gb: Option<f64>,
        /// Vergrößert zu kleine konsistente Dateien auf Zielgröße
        #[arg(long)]
        expand_smaller: bool,
        /// Füllt Lücken in der Datei-Sequenz
        #[arg(long)]
        fill_gaps: bool,
        /// Beschädigte Dateien überschreiben (Standard: true)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        overwrite_corrupted: bool,
        /// Startet den Test direkt nach der Rekonstruktion
        #[arg(long)]
        start: bool,
        /// JSON-Ausgabe
        #[arg(long)]
        json: bool,
    },

    /// Löscht alle disktest_*.dat Testdateien im Zielverzeichnis
    Clean {
        /// Zielverzeichnis
        target_path: PathBuf,
        /// Löscht auch disktest_session.json
        #[arg(long)]
        include_session: bool,
        /// Bestätigt die Löschung ohne Rückfrage
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// Scannt alle Laufwerke nach gespeicherten Sessions und verwaisten Testdateien
    Scan {
        /// Suchtiefe
        #[arg(long, value_enum, default_value_t = CliScanDepth::One)]
        depth: CliScanDepth,
        /// Scan-Timeout in Millisekunden
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
        /// Erwartete Dateigröße in MB (für Orphan-Analyse)
        #[arg(long, default_value_t = 1024)]
        file_size_mb: u64,
        /// JSON-Ausgabe
        #[arg(long)]
        json: bool,
    },

    /// Zeigt Laufwerksinformationen (alle Laufwerke oder ein bestimmtes Verzeichnis)
    Info {
        /// Optionaler Pfad
        target_path: Option<PathBuf>,
        /// JSON-Ausgabe
        #[arg(long)]
        json: bool,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum CliScanDepth {
    Root,
    One,
    Two,
}

impl From<CliScanDepth> for ScanDepth {
    fn from(value: CliScanDepth) -> Self {
        match value {
            CliScanDepth::Root => ScanDepth::RootOnly,
            CliScanDepth::One => ScanDepth::OneLevel,
            CliScanDepth::Two => ScanDepth::TwoLevels,
        }
    }
}

fn main() -> ExitCode {
    match try_main() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Fehler: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn try_main() -> Result<ExitCode> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Run {
            target_path,
            size_gb,
            whole_drive,
            file_size_mb,
            chunk_size_mb,
            patterns,
            log_dir,
            log_in_userdir,
            no_direct_io,
            resume,
            force,
            json,
        } => cmd_run(
            target_path,
            size_gb,
            whole_drive,
            file_size_mb,
            chunk_size_mb,
            patterns.as_deref(),
            log_dir,
            log_in_userdir,
            no_direct_io,
            resume,
            force,
            json,
        ),

        Commands::Resume {
            target_path,
            size_gb,
            chunk_size_mb,
            patterns,
            no_fill_gaps,
            log_dir,
            log_in_userdir,
            no_direct_io,
            json,
        } => cmd_resume(
            target_path,
            size_gb,
            chunk_size_mb,
            patterns.as_deref(),
            no_fill_gaps,
            log_dir,
            log_in_userdir,
            no_direct_io,
            json,
        ),

        Commands::Analyze {
            target_path,
            file_size_mb,
            chunk_size_mb,
            json,
        } => cmd_analyze(&target_path, file_size_mb, chunk_size_mb, json),

        Commands::Recover {
            target_path,
            file_size_mb,
            size_gb,
            expand_smaller,
            fill_gaps,
            overwrite_corrupted,
            start,
            json,
        } => cmd_recover(
            &target_path,
            file_size_mb,
            size_gb,
            expand_smaller,
            fill_gaps,
            overwrite_corrupted,
            start,
            json,
        ),

        Commands::Clean {
            target_path,
            include_session,
            yes,
        } => cmd_clean(&target_path, include_session, yes),

        Commands::Scan {
            depth,
            timeout_ms,
            file_size_mb,
            json,
        } => cmd_scan(depth.into(), timeout_ms, file_size_mb, json),

        Commands::Info { target_path, json } => cmd_info(target_path, json),
    }
}

fn parse_patterns(raw: &str) -> Result<Vec<PatternType>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pat = PatternType::from_code(trimmed)
            .with_context(|| format!("Unbekanntes Muster '{trimmed}'. Erlaubt: 00, ff, aa, 55, rnd"))?;
        if !out.contains(&pat) {
            out.push(pat);
        }
    }
    if out.is_empty() {
        bail!("Mindestens ein Testmuster muss angegeben werden.");
    }
    Ok(out)
}

fn resolve_log_dir(log_dir: Option<PathBuf>, log_in_userdir: bool) -> Option<PathBuf> {
    if log_dir.is_some() {
        log_dir
    } else if log_in_userdir {
        Some(default_user_log_dir())
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_run(
    target_path: PathBuf,
    size_gb: Option<f64>,
    whole_drive: bool,
    file_size_mb: u64,
    chunk_size_mb: usize,
    patterns_raw: Option<&str>,
    log_dir: Option<PathBuf>,
    log_in_userdir: bool,
    no_direct_io: bool,
    resume: bool,
    force: bool,
    json: bool,
) -> Result<ExitCode> {
    if !target_path.exists() || !target_path.is_dir() {
        bail!("Zielpfad existiert nicht oder ist kein Verzeichnis: {}", target_path.display());
    }

    let sm = SessionManager::new(&target_path);
    if sm.exists() && resume {
        return cmd_resume(
            target_path,
            size_gb,
            None,
            patterns_raw,
            false,
            log_dir,
            log_in_userdir,
            no_direct_io,
            json,
        );
    }
    if sm.exists() && !force {
        bail!(
            "Eine gespeicherte Session existiert in {}. Nutze 'disktest resume {}', --resume oder --force.",
            target_path.display(),
            target_path.display()
        );
    }

    let file_size_bytes = file_size_mb
        .checked_mul(1024 * 1024)
        .context("Dateigröße läuft über.")?;
    let chunk_size = chunk_size_mb
        .checked_mul(1024 * 1024)
        .context("Chunk-Größe läuft über.")?;
    if file_size_bytes < chunk_size as u64 {
        bail!(
            "Dateigröße ({file_size_mb} MB) muss mindestens der Chunk-Größe ({chunk_size_mb} MB) entsprechen."
        );
    }

    let selected_patterns = parse_patterns(patterns_raw.unwrap_or("00,ff,aa,55,rnd"))?;
    let fm = FileManager::new(&target_path, file_size_bytes, None)?;

    if !force && fm.files_exist() {
        bail!(
            "Im Verzeichnis {} existieren bereits Testdateien. Nutze 'disktest analyze/recover' oder --force zum Überschreiben.",
            target_path.display()
        );
    }

    let total_size_bytes = if whole_drive {
        let space = get_disk_space(&target_path)?;
        let existing = fm.get_existing_files_size();
        let available = space.free_bytes.saturating_add(existing);
        let eff_file_size = (file_size_bytes / chunk_size as u64) * chunk_size as u64;
        let max_files = available / eff_file_size;
        if max_files == 0 {
            bail!(
                "Nicht genügend Speicherplatz auf {} (verfügbar: {}).",
                target_path.display(),
                format_bytes(available)
            );
        }
        max_files * eff_file_size
    } else if let Some(gb) = size_gb {
        if gb <= 0.0 || !gb.is_finite() {
            bail!("--size-gb muss größer als 0 sein.");
        }
        (gb * 1024.0 * 1024.0 * 1024.0) as u64
    } else {
        bail!("Bitte gib entweder --size-gb <GB> oder --whole-drive an.");
    };

    if sm.exists() && force {
        let _ = sm.delete();
    }

    let mut config = TestConfig::new(target_path.clone(), file_size_bytes, total_size_bytes);
    config.chunk_size = chunk_size;
    config.selected_patterns = selected_patterns;
    config.log_dir = resolve_log_dir(log_dir, log_in_userdir);
    config.use_direct_io = !no_direct_io;

    let mut settings = AppSettings::load();
    settings.set_last_path(target_path.to_string_lossy().to_string());
    settings.add_recent_session(target_path.to_string_lossy().to_string());
    let _ = settings.save();

    run_engine_with_output(config, json)
}

#[allow(clippy::too_many_arguments)]
fn cmd_resume(
    target_path: PathBuf,
    size_gb: Option<f64>,
    chunk_size_mb: Option<usize>,
    patterns_raw: Option<&str>,
    no_fill_gaps: bool,
    log_dir: Option<PathBuf>,
    log_in_userdir: bool,
    no_direct_io: bool,
    json: bool,
) -> Result<ExitCode> {
    let sm = SessionManager::new(&target_path);
    let mut session = sm.load().with_context(|| {
        format!(
            "Keine gültige Session in {} gefunden.",
            target_path.display()
        )
    })?;

    let file_size_bytes = ((session.file_size_gb * 1024.0 * 1024.0 * 1024.0).round() as u64).max(1);

    if let Some(gb) = size_gb {
        if gb <= 0.0 || !gb.is_finite() {
            bail!("--size-gb muss größer als 0 sein.");
        }
        session.total_size_gb = gb;
        session.file_count = (gb / session.file_size_gb).floor().max(1.0) as usize;
    }

    let selected_patterns = if let Some(raw) = patterns_raw {
        let parsed = parse_patterns(raw)?;
        let codes: Vec<String> = parsed.iter().map(|p| p.as_code().to_string()).collect();
        session.selected_patterns = codes;
        parsed
    } else {
        session.parsed_selected_patterns()
    };

    // Dateinamen-Migration prüfen
    let fm = FileManager::new(&target_path, file_size_bytes, Some(session.file_count))?;
    let (renamed, _) = fm.migrate_old_filenames();
    if renamed > 0 && !json {
        println!("Migration: {renamed} Dateien auf neues Namensschema umbenannt.");
    }

    // Chunk-Größe: CLI-Flag -> gespeicherte Session -> Default
    let desired_chunk = match chunk_size_mb {
        Some(mb) => mb
            .checked_mul(1024 * 1024)
            .context("Chunk-Größe läuft über.")?,
        None => session.chunk_size.unwrap_or(DEFAULT_CHUNK_SIZE),
    };
    let chunk_size = desired_chunk.min(file_size_bytes as usize).max(1);
    if !no_fill_gaps {
        let analyzer = FileAnalyzer::new(&target_path, file_size_bytes, chunk_size)?;
        let results = analyzer.analyze_existing_files();
        let (filled, fill_err) =
            analyzer.fill_missing_files(&results, session.file_count, |idx, total, name| {
                if !json {
                    println!("Fülle Lücke {idx}/{total}: {name}");
                }
            })?;
        if filled > 0 && !json {
            println!("{filled} fehlende Datei(en) gefüllt ({fill_err} Fehler).");
        }
    }

    let total_size_bytes = ((session.total_size_gb * 1024.0 * 1024.0 * 1024.0).round() as u64).max(file_size_bytes);
    let mut config = TestConfig::new(target_path.clone(), file_size_bytes, total_size_bytes);
    config.chunk_size = chunk_size;
    config.selected_patterns = selected_patterns;
    config.resume_session = Some(session);
    config.log_dir = resolve_log_dir(log_dir, log_in_userdir);
    config.use_direct_io = !no_direct_io;

    let mut settings = AppSettings::load();
    settings.add_recent_session(target_path.to_string_lossy().to_string());
    let _ = settings.save();

    run_engine_with_output(config, json)
}

fn run_engine_with_output(config: TestConfig, json: bool) -> Result<ExitCode> {
    let (engine, control) = TestEngine::new(config)?;
    let interrupted = Arc::new(AtomicBool::new(false));
    let interrupted_handler = interrupted.clone();
    let ctrl_handler = control.clone();

    let _ = ctrlc::set_handler(move || {
        interrupted_handler.store(true, Ordering::SeqCst);
        ctrl_handler.stop();
    });

    if json {
        let mut was_stopped = false;
        let summary = engine.run(|ev| {
            if matches!(ev, TestEvent::Stopped { .. }) {
                was_stopped = true;
            }
            if let Ok(line) = serde_json::to_string(&ev) {
                println!("{line}");
                let _ = io::stdout().flush();
            }
        })?;

        if interrupted.load(Ordering::SeqCst) || was_stopped {
            return Ok(ExitCode::from(130));
        }
        return if summary.error_count == 0 {
            Ok(ExitCode::SUCCESS)
        } else {
            Ok(ExitCode::from(2))
        };
    }

    let mp = MultiProgress::new();
    let test_bar = mp.add(ProgressBar::new(1000));
    test_bar.set_style(
        ProgressStyle::with_template(
            "Gesamt  [{bar:30.cyan/blue}] {percent:>3}% | {msg}",
        )?
        .progress_chars("█▓░"),
    );
    let phase_bar = mp.add(ProgressBar::new(1000));
    phase_bar.set_style(
        ProgressStyle::with_template(
            "Phase   [{bar:30.green/black}] {percent:>3}% | {msg}",
        )?
        .progress_chars("█▓░"),
    );

    let mut current_pattern = String::from("--");
    let mut current_phase = String::from("--");
    let mut current_file = String::from("--");
    let mut was_stopped = false;
    let mut err_count = 0usize;

    let summary = engine.run(|event| match event {
        TestEvent::PatternChanged {
            index,
            total,
            display_name,
            ..
        } => {
            current_pattern = format!("{}/{total} ({display_name})", index + 1);
            test_bar.set_message(format!("{current_pattern} | {current_phase}"));
        }
        TestEvent::PhaseChanged { display_name, .. } => {
            current_phase = display_name;
            phase_bar.set_position(0);
            test_bar.set_message(format!("{current_pattern} | {current_phase}"));
        }
        TestEvent::FileChanged {
            index,
            total,
            filename,
        } => {
            current_file = format!("{}/{total} ({filename})", index + 1);
        }
        TestEvent::Progress {
            test_percent,
            phase_percent,
            speed_mbps,
            eta_seconds,
            ..
        } => {
            test_bar.set_position((test_percent * 10.0) as u64);
            phase_bar.set_position((phase_percent * 10.0) as u64);
            test_bar.set_message(format!(
                "{current_pattern} | {current_phase} | {} | ETA: {} | Fehler: {err_count}",
                format_speed_mbps(speed_mbps),
                format_duration(eta_seconds)
            ));
            phase_bar.set_message(current_file.clone());
        }
        TestEvent::ErrorOccurred { error } => {
            err_count += 1;
            let _ = mp.println(format!(
                "[ERROR]   {} - {}",
                error.file.as_deref().unwrap_or("?"),
                error.message
            ));
        }
        TestEvent::Stopped {
            session_path,
            message,
        } => {
            was_stopped = true;
            let _ = mp.println(format!(
                "\n{message}\nSession: {}\nFortsetzen mit: disktest resume \"{}\"",
                session_path.display(),
                session_path.parent().unwrap_or(Path::new(".")).display()
            ));
        }
        _ => {}
    })?;

    test_bar.finish_and_clear();
    phase_bar.finish_and_clear();

    if interrupted.load(Ordering::SeqCst) || was_stopped {
        return Ok(ExitCode::from(130));
    }

    println!("============================================================");
    println!("Test abgeschlossen");
    println!("  Dauer:         {}", format_duration(summary.elapsed_seconds));
    println!("  Datenmenge:    {}", format_bytes(summary.bytes_processed));
    println!("  Geschw.:       {}", format_speed_mbps(summary.avg_speed_mbps));
    println!("  Fehler:        {}", summary.error_count);
    println!("  Log-Datei:     {}", summary.log_path.display());
    println!("============================================================");

    if summary.error_count == 0 {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(2))
    }
}

fn cmd_analyze(
    target_path: &Path,
    file_size_mb: u64,
    chunk_size_mb: usize,
    json: bool,
) -> Result<ExitCode> {
    let file_size_bytes = file_size_mb * 1024 * 1024;
    let chunk_size = (chunk_size_mb * 1024 * 1024).min(file_size_bytes as usize).max(1);
    let analyzer = FileAnalyzer::new(target_path, file_size_bytes, chunk_size)?;
    let results = analyzer.analyze_existing_files();
    let categorized = analyzer.categorize_files(&results);
    let missing = analyzer.find_missing_indices(&results);
    let estimate = analyzer.estimate_current_pattern(&results);

    if json {
        let payload = serde_json::json!({
            "target_path": target_path.to_string_lossy(),
            "expected_file_size_bytes": analyzer.expected_size(),
            "total_files": results.len(),
            "complete": categorized.complete.len(),
            "smaller_consistent": categorized.smaller_consistent.len(),
            "corrupted_incomplete": categorized.corrupted_incomplete.len(),
            "missing_indices": missing,
            "estimated_pattern": estimate.map(|(p, c)| serde_json::json!({
                "code": p.as_code(),
                "display_name": p.display_name(),
                "complete_count": c,
            })),
            "files": results,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(ExitCode::SUCCESS);
    }

    println!("Analyse für: {}", target_path.display());
    println!(
        "  Erwartete Dateigröße: {}",
        format_bytes(analyzer.expected_size())
    );
    println!("  Gefundene Dateien:    {}", results.len());
    println!("  Vollständig:          {}", categorized.complete.len());
    println!(
        "  Zu klein (konsistent):{}",
        categorized.smaller_consistent.len()
    );
    println!(
        "  Beschädigt/Unfertig:  {}",
        categorized.corrupted_incomplete.len()
    );
    println!("  Lücken in Sequenz:    {}", missing.len());
    if let Some((pat, count)) = estimate {
        println!(
            "  Geschätztes Muster:   {} ({count} vollständige Dateien)",
            pat.display_name()
        );
    }
    if let Some(ScannedSession::ActiveSession {
        progress_percent,
        pattern_name,
        error_count,
        ..
    }) = check_path_for_session(target_path, file_size_bytes, chunk_size)
    {
        println!(
            "  Aktive Session:       {progress_percent:.1}% | Muster: {pattern_name} | Fehler: {error_count}"
        );
    }

    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn cmd_recover(
    target_path: &Path,
    file_size_mb: u64,
    size_gb: Option<f64>,
    expand_smaller: bool,
    fill_gaps: bool,
    overwrite_corrupted: bool,
    start: bool,
    json: bool,
) -> Result<ExitCode> {
    let file_size_bytes = file_size_mb * 1024 * 1024;
    let chunk_size = DEFAULT_CHUNK_SIZE.min(file_size_bytes as usize).max(1);
    let analyzer = FileAnalyzer::new(target_path, file_size_bytes, chunk_size)?;
    let mut results = analyzer.analyze_existing_files();
    if results.is_empty() {
        bail!("Keine Testdateien in {} gefunden.", target_path.display());
    }

    let categorized = analyzer.categorize_files(&results);
    let mut expanded_count = 0usize;
    if expand_smaller && !categorized.smaller_consistent.is_empty() {
        for f in &categorized.smaller_consistent {
            if let Some(pat) = f.detected_pattern {
                if !json {
                    println!(
                        "Vergrößere {} auf {}...",
                        f.filepath.file_name().unwrap_or_default().to_string_lossy(),
                        format_bytes(analyzer.expected_size())
                    );
                }
                analyzer.expand_file_to_target_size(&f.filepath, pat, |_, _| {})?;
                expanded_count += 1;
            }
        }
        results = analyzer.analyze_existing_files();
    }

    let mut filled_count = 0usize;
    if fill_gaps {
        let (filled, _) = analyzer.fill_missing_files(&results, results.len(), |i, total, name| {
            if !json {
                println!("Fülle Lücke {i}/{total}: {name}");
            }
        })?;
        filled_count = filled;
        results = analyzer.analyze_existing_files();
    }

    let existing_gb =
        results.iter().map(|r| r.actual_size).sum::<u64>() as f64 / (1024.0 * 1024.0 * 1024.0);
    let requested_gb = size_gb.unwrap_or_else(|| existing_gb.max(file_size_mb as f64 / 1024.0));

    let session = analyzer.reconstruct_session(
        &results,
        requested_gb,
        PATTERN_SEQUENCE.to_vec(),
        overwrite_corrupted,
    )?;

    if json && !start {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "status": "reconstructed",
                "expanded_files": expanded_count,
                "filled_gaps": filled_count,
                "session": session,
            }))?
        );
        return Ok(ExitCode::SUCCESS);
    } else if !json {
        println!(
            "Session rekonstruiert in {} (Muster: {}, ab Datei {}).",
            target_path.display(),
            session.current_pattern_name,
            session.current_file_index + 1
        );
        if expanded_count > 0 {
            println!("  Vergrößerte Dateien: {expanded_count}");
        }
        if filled_count > 0 {
            println!("  Gefüllte Lücken:     {filled_count}");
        }
    }

    if start {
        cmd_resume(
            target_path.to_path_buf(),
            None,
            None,
            None,
            true,
            None,
            false,
            false,
            json,
        )
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn cmd_clean(target_path: &Path, include_session: bool, yes: bool) -> Result<ExitCode> {
    let fm = FileManager::new(target_path, 1024 * 1024, None)?;
    let count = fm.count_existing_files();
    let size = fm.get_existing_files_size();
    let sm = SessionManager::new(target_path);
    let has_session = include_session && sm.exists();

    if count == 0 && !has_session {
        println!("Keine Testdateien in {} gefunden.", target_path.display());
        return Ok(ExitCode::SUCCESS);
    }

    if !yes {
        print!(
            "Sollen {count} Testdateien ({}) in {}{} wirklich gelöscht werden? [j/N]: ",
            format_bytes(size),
            target_path.display(),
            if has_session {
                " inkl. disktest_session.json"
            } else {
                ""
            }
        );
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        let ans = answer.trim().to_ascii_lowercase();
        if !matches!(ans.as_str(), "j" | "ja" | "y" | "yes") {
            println!("Abgebrochen.");
            return Ok(ExitCode::SUCCESS);
        }
    }

    let (deleted, errors) = fm.delete_test_files();
    println!("{deleted} Testdatei(en) gelöscht ({errors} Fehler).");
    if has_session {
        sm.delete()?;
        println!("Session-Datei gelöscht.");
    }
    Ok(if errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn cmd_scan(
    depth: ScanDepth,
    timeout_ms: u64,
    file_size_mb: u64,
    json: bool,
) -> Result<ExitCode> {
    let settings = AppSettings::load();
    let recent = settings.recent_session_paths();
    let file_size_bytes = file_size_mb * 1024 * 1024;
    let chunk_size = DEFAULT_CHUNK_SIZE.min(file_size_bytes as usize).max(1);
    let found = scan_drives_for_sessions(&recent, depth, timeout_ms, file_size_bytes, chunk_size);

    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(ExitCode::SUCCESS);
    }

    if found.is_empty() {
        println!("Keine Sessions oder verwaisten Testdateien gefunden.");
        return Ok(ExitCode::SUCCESS);
    }

    println!("Gefundene Sessions / Testdateien ({}):", found.len());
    for (i, item) in found.iter().enumerate() {
        match item {
            ScannedSession::ActiveSession {
                path,
                progress_percent,
                pattern_name,
                error_count,
                file_count,
                last_modified,
            } => {
                println!(
                    "  [{}] {} (Session: {:.1}%, Muster: {}, Dateien: {}, Fehler: {}{})",
                    i + 1,
                    path.display(),
                    progress_percent,
                    pattern_name,
                    file_count,
                    error_count,
                    last_modified
                        .as_deref()
                        .map(|m| format!(", geändert: {m}"))
                        .unwrap_or_default()
                );
            }
            ScannedSession::OrphanedFiles {
                path,
                file_count,
                detected_pattern,
                total_size_gb,
                last_modified,
            } => {
                println!(
                    "  [{}] {} (Verwaiste Dateien: {}, ~{:.1} GB, Muster: {}{})",
                    i + 1,
                    path.display(),
                    file_count,
                    total_size_gb,
                    detected_pattern.as_deref().unwrap_or("unbekannt"),
                    last_modified
                        .as_deref()
                        .map(|m| format!(", geändert: {m}"))
                        .unwrap_or_default()
                );
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_info(target_path: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    if let Some(path) = target_path {
        let summary = get_disk_info_summary(&path)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&summary)?);
        } else {
            println!("Pfad:         {}", summary.path);
            println!(
                "Laufwerk:     {}",
                summary
                    .drive_letter
                    .map(|c| format!("{c}:\\"))
                    .unwrap_or_else(|| "-".to_string())
            );
            println!(
                "Beschreibbar: {}",
                if summary.writable { "Ja" } else { "Nein" }
            );
            println!("Gesamt:       {}", summary.total_formatted);
            println!("Belegt:       {}", summary.used_formatted);
            println!("Frei:         {}", summary.free_formatted);
        }
        return Ok(ExitCode::SUCCESS);
    }

    let drives = list_available_drives();
    let summaries: Vec<_> = drives
        .iter()
        .filter_map(|p| get_disk_info_summary(p).ok())
        .collect();

    if json {
        println!("{}", serde_json::to_string_pretty(&summaries)?);
    } else {
        println!("Verfügbare Laufwerke ({}):", summaries.len());
        for s in summaries {
            println!(
                "  {:<8} Frei: {:>10} / {:>10}  (beschreibbar: {})",
                s.path,
                s.free_formatted,
                s.total_formatted,
                if s.writable { "ja" } else { "nein" }
            );
        }
    }

    Ok(ExitCode::SUCCESS)
}
