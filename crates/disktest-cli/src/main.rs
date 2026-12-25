use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use disktest_core::{
    check_path_for_session, default_user_log_dir, evaluate_pattern_selection, format_bytes,
    format_duration, format_speed_mbps, get_disk_info_summary, get_disk_space, get_volume_info,
    list_available_drives, query_drive_health, recommend_patterns_for_volume,
    run_fake_capacity_probe, scan_drives_for_sessions, AppSettings, DeviceProfile, FileAnalyzer,
    FileManager, PatternType, ProbeConfig, ScanDepth, ScannedSession, SessionManager, TestConfig,
    TestEngine, TestEvent, DEFAULT_CHUNK_SIZE, PATTERN_SEQUENCE,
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
        /// Geräte-Profil (auto erkennt SSD/NVMe, HDD und USB automatisch)
        #[arg(long, value_enum, default_value_t = CliDeviceProfile::Auto)]
        profile: CliDeviceProfile,
        /// Zu testende Gesamtgröße in GB
        #[arg(long, conflicts_with = "whole_drive")]
        size_gb: Option<f64>,
        /// Nutzt den gesamten verfügbaren Speicher (inkl. vorhandener Testdateien)
        #[arg(long)]
        whole_drive: bool,
        /// Größe einer einzelnen Testdatei in MB (Standard: 1024, max. 2048 bei FAT32)
        #[arg(long, default_value_t = 1024)]
        file_size_mb: u64,
        /// Chunk-Größe in MB (Standard: vom Profil, z.B. 32 MB für SSD/HDD, 8 MB für USB)
        #[arg(long)]
        chunk_size_mb: Option<usize>,
        /// Komma-getrennte Testmuster (überschreibt das Profil, z.B. 00,ff,aa,55,rnd)
        #[arg(long)]
        patterns: Option<String>,
        /// Manuelle Warn-Schwelle für langsame Chunks in Sekunden (Standard: adaptiv)
        #[arg(long)]
        io_timeout_secs: Option<f64>,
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
        /// Zeigt Laufwerkserkennung & Muster-Empfehlung vor Teststart und fragt nach Bestätigung
        #[arg(long)]
        confirm: bool,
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
        /// Manuelle Warn-Schwelle für langsame Chunks in Sekunden (Standard: adaptiv)
        #[arg(long)]
        io_timeout_secs: Option<f64>,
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

    /// Schneller Fake-Kapazitätstest (erkennt Wrap-Around & Null-Seiten)
    Probe {
        /// Zielverzeichnis / Laufwerk
        target_path: PathBuf,
        /// Zu prüfende Größe in GB (Standard: freier Speicher, max. 1 GB)
        #[arg(long)]
        size_gb: Option<f64>,
        /// Blockgröße in MB (Standard: 1)
        #[arg(long, default_value_t = 1)]
        block_size_mb: usize,
        /// Probe-Dateien nach Abschluss behalten
        #[arg(long)]
        keep_files: bool,
        /// Deaktiviert Direct I/O
        #[arg(long)]
        no_direct_io: bool,
        /// JSON-Ausgabe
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

#[derive(Copy, Clone, Debug, ValueEnum)]
enum CliDeviceProfile {
    Auto,
    Ssd,
    Hdd,
    Usb,
}

impl From<CliDeviceProfile> for DeviceProfile {
    fn from(value: CliDeviceProfile) -> Self {
        match value {
            CliDeviceProfile::Auto => DeviceProfile::Auto,
            CliDeviceProfile::Ssd => DeviceProfile::Ssd,
            CliDeviceProfile::Hdd => DeviceProfile::Hdd,
            CliDeviceProfile::Usb => DeviceProfile::Usb,
        }
    }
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
            profile,
            size_gb,
            whole_drive,
            file_size_mb,
            chunk_size_mb,
            patterns,
            io_timeout_secs,
            log_dir,
            log_in_userdir,
            no_direct_io,
            resume,
            force,
            confirm,
            json,
        } => cmd_run(
            target_path,
            profile.into(),
            size_gb,
            whole_drive,
            file_size_mb,
            chunk_size_mb,
            patterns.as_deref(),
            io_timeout_secs,
            log_dir,
            log_in_userdir,
            no_direct_io,
            resume,
            force,
            confirm,
            json,
        ),

        Commands::Resume {
            target_path,
            size_gb,
            chunk_size_mb,
            patterns,
            io_timeout_secs,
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
            io_timeout_secs,
            no_fill_gaps,
            log_dir,
            log_in_userdir,
            no_direct_io,
            json,
        ),

        Commands::Probe {
            target_path,
            size_gb,
            block_size_mb,
            keep_files,
            no_direct_io,
            json,
        } => cmd_probe(target_path, size_gb, block_size_mb, keep_files, no_direct_io, json),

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
    profile: DeviceProfile,
    size_gb: Option<f64>,
    whole_drive: bool,
    file_size_mb: u64,
    chunk_size_mb: Option<usize>,
    patterns_raw: Option<&str>,
    io_timeout_secs: Option<f64>,
    log_dir: Option<PathBuf>,
    log_in_userdir: bool,
    no_direct_io: bool,
    resume: bool,
    force: bool,
    confirm: bool,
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
            chunk_size_mb,
            patterns_raw,
            io_timeout_secs,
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

    // Laufwerksinfo & Geräte-Profil auflösen
    let volume = get_volume_info(&target_path);
    let preset = profile.preset(&volume);
    let effective_file_size_mb = if let Some(cap) = preset.max_file_size_mb {
        if file_size_mb > cap {
            if !json {
                println!(
                    "Hinweis: FAT32 erkannt – Dateigröße wird automatisch von {file_size_mb} MB auf {cap} MB begrenzt."
                );
            }
            cap
        } else {
            file_size_mb
        }
    } else {
        file_size_mb
    };

    let file_size_bytes = effective_file_size_mb
        .checked_mul(1024 * 1024)
        .context("Dateigröße läuft über.")?;
    let mut chunk_size = match chunk_size_mb {
        Some(mb) => mb
            .checked_mul(1024 * 1024)
            .context("Chunk-Größe läuft über.")?,
        None => preset.chunk_size_bytes,
    };
    if file_size_bytes < chunk_size as u64 {
        bail!(
            "Dateigröße ({effective_file_size_mb} MB) muss mindestens der Chunk-Größe ({} MB) entsprechen.",
            chunk_size / (1024 * 1024)
        );
    }

    let mut selected_patterns = match patterns_raw {
        Some(raw) => parse_patterns(raw)?,
        None => preset.patterns.clone(),
    };
    let rec = recommend_patterns_for_volume(&volume);
    let rec_codes = rec
        .patterns
        .iter()
        .map(|p| p.as_code())
        .collect::<Vec<_>>()
        .join(",");
    let selected_codes = selected_patterns
        .iter()
        .map(|p| p.as_code())
        .collect::<Vec<_>>()
        .join(",");
    let mismatch_advice = evaluate_pattern_selection(&volume, &selected_patterns);

    if !json {
        println!(
            "Laufwerk:   {} ({})",
            rec.drive_label,
            volume.short_badge()
        );
        println!(
            "Empfehlung: {} (Profil: {}, Chunk: {}) – {}",
            rec_codes,
            rec.profile.as_code(),
            format_bytes(rec.chunk_size_bytes as u64),
            rec.reason
        );
        println!(
            "Auswahl:    {} (Profil: {}, Chunk: {})",
            selected_codes,
            preset.profile.display_name(),
            format_bytes(chunk_size as u64)
        );
        if let Some(ref advice) = mismatch_advice {
            println!("Hinweis:    {advice}");
        }
    }

    if confirm && !json {
        if mismatch_advice.is_some() {
            print!(
                "Empfohlenes Muster ({rec_codes}) statt ({selected_codes}) übernehmen? [J=Empfehlung / n=Aktuelle behalten / a=Abbrechen]: "
            );
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            let ans = answer.trim().to_ascii_lowercase();
            match ans.as_str() {
                "" | "j" | "ja" | "y" | "yes" => {
                    selected_patterns = rec.patterns.clone();
                    if chunk_size_mb.is_none() && file_size_bytes >= rec.chunk_size_bytes as u64 {
                        chunk_size = rec.chunk_size_bytes;
                    }
                    println!("Empfehlung übernommen: {rec_codes}");
                }
                "n" | "nein" | "k" => {
                    println!("Aktuelle Auswahl beibehalten: {selected_codes}");
                }
                _ => {
                    println!("Abgebrochen.");
                    return Ok(ExitCode::SUCCESS);
                }
            }
        } else {
            print!(
                "Test mit erkanntem Laufwerkstyp ({}) und Muster ({selected_codes}) starten? [J/n]: ",
                rec.drive_label
            );
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            let ans = answer.trim().to_ascii_lowercase();
            if !matches!(ans.as_str(), "" | "j" | "ja" | "y" | "yes") {
                println!("Abgebrochen.");
                return Ok(ExitCode::SUCCESS);
            }
        }
    }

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
    config.io_timeout_warning_secs = io_timeout_secs;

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
    io_timeout_secs: Option<f64>,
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
    config.io_timeout_warning_secs = io_timeout_secs;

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
    if let Some(ref snap) = summary.health_after {
        println!("  Health:        {}", snap.summary_line());
    }
    if let Some(ref delta) = summary.health_delta {
        if let Some(dt) = delta.temp_delta_c {
            println!("  Temp-Delta:    {dt:+} °C");
        }
        if delta.new_media_errors > 0 {
            println!("  NEUE MEDIA-ERRORS: {}!", delta.new_media_errors);
        }
    }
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

fn cmd_probe(
    target_path: PathBuf,
    size_gb: Option<f64>,
    block_size_mb: usize,
    keep_files: bool,
    no_direct_io: bool,
    json: bool,
) -> Result<ExitCode> {
    let block_size_bytes = block_size_mb
        .checked_mul(1024 * 1024)
        .context("Blockgröße läuft über.")?;
    let probe_size_bytes = size_gb.map(|gb| (gb * 1024.0 * 1024.0 * 1024.0) as u64);

    let cfg = ProbeConfig {
        target_path: target_path.clone(),
        probe_size_bytes,
        block_size_bytes,
        cleanup: !keep_files,
        use_direct_io: !no_direct_io,
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_handler = cancel.clone();
    let _ = ctrlc::set_handler(move || {
        cancel_handler.store(true, Ordering::SeqCst);
    });

    let bar = if !json {
        let b = ProgressBar::new(1000);
        b.set_style(
            ProgressStyle::with_template("Probe   [{bar:30.magenta/black}] {percent:>3}% | {msg}")?
                .progress_chars("█▓░"),
        );
        Some(b)
    } else {
        None
    };

    let res = run_fake_capacity_probe(&cfg, &cancel, |p| {
        if let Some(ref b) = bar {
            let pct = if p.total_blocks > 0 {
                (p.blocks_done as f64 / p.total_blocks as f64) * 1000.0
            } else {
                0.0
            };
            b.set_position(pct as u64);
            b.set_message(format!(
                "{} | {}/{} Blöcke | {}",
                p.phase,
                p.blocks_done,
                p.total_blocks,
                format_speed_mbps(p.speed_mbps)
            ));
        }
    })?;

    if let Some(b) = bar {
        b.finish_and_clear();
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!("============================================================");
        println!("Fake-Kapazitäts-Schnelltest: {}", target_path.display());
        println!("  Geprüft:       {} ({} Blöcke)", format_bytes(res.bytes_tested), res.blocks_verified);
        println!("  OK:            {}", res.ok_blocks);
        println!("  Null-Blöcke:   {}", res.zeroed_blocks);
        println!("  Wrap-Around:   {}", res.wrapped_blocks);
        println!("  Beschädigt:    {}", res.corrupted_blocks);
        println!("  Dauer:         {}", format_duration(res.elapsed_seconds));
        if res.suspected_fake {
            println!("  ERGEBNIS:      VERDACHT AUF FAKE-KAPAZITÄT!");
            if let Some(real) = res.estimated_real_bytes {
                println!("  Geschätzt echt: ~{}", format_bytes(real));
            }
        } else if res.cancelled {
            println!("  ERGEBNIS:      Abgebrochen");
        } else if res.corrupted_blocks > 0 {
            println!("  ERGEBNIS:      FEHLER GEFUNDEN");
        } else {
            println!("  ERGEBNIS:      OK (keine Wrap-Around-/Null-Anzeichen)");
        }
        println!("============================================================");
    }

    if res.cancelled {
        Ok(ExitCode::from(130))
    } else if res.suspected_fake || res.corrupted_blocks > 0 {
        Ok(ExitCode::from(2))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn cmd_info(target_path: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    if let Some(path) = target_path {
        let summary = get_disk_info_summary(&path)?;
        let health = query_drive_health(&path);
        if json {
            let mut val = serde_json::to_value(&summary)?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("health".to_string(), serde_json::to_value(&health)?);
            }
            println!("{}", serde_json::to_string_pretty(&val)?);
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
                "Dateisystem:  {}",
                summary.filesystem.as_deref().unwrap_or("-")
            );
            println!(
                "Bus / Medium: {} / {}",
                summary.bus_type.display_name(),
                summary.media_type.display_name()
            );
            println!("Typ:          {}", summary.drive_type_label);
            println!(
                "Profil (Empf.): {}",
                summary.recommended_profile.display_name()
            );
            println!(
                "Empf. Muster: {}",
                summary.recommended_patterns.join(", ")
            );
            println!("Begründung:   {}", summary.recommendation_reason);
            println!(
                "Beschreibbar: {}",
                if summary.writable { "Ja" } else { "Nein" }
            );
            println!("Gesamt:       {}", summary.total_formatted);
            println!("Belegt:       {}", summary.used_formatted);
            println!("Frei:         {}", summary.free_formatted);
            if let Some(ref h) = health {
                println!("Health:       {}", h.summary_line());
            }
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
                "  {:<6} {:<6} {:<5} {:<4} Frei: {:>10} / {:>10}  (Empf.: {} [{}])",
                s.path,
                s.filesystem.as_deref().unwrap_or("-"),
                s.bus_type.display_name(),
                s.media_type.display_name(),
                s.free_formatted,
                s.total_formatted,
                s.recommended_profile.as_code(),
                s.recommended_patterns.join(",")
            );
        }
    }

    Ok(ExitCode::SUCCESS)
}
