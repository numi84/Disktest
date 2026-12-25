# DiskTest (Rust Edition)

Nicht-destruktive Festplattentests auf Dateisystem-Ebene – inspiriert von Linux `badblocks`.
In Version **2.0.0** vollständig nach **Rust** refaktoriert, als Cargo-Workspace mit geteilter Core-Bibliothek, vollwertiger **CLI** und nativer **egui/eframe-GUI**.

> Der frühere Python/PySide6-Stand bleibt vollständig in der Git-Historie erhalten.

## Projektstruktur

```text
Disktest/
├── Cargo.toml                  # Workspace-Manifest
├── Cargo.lock                  # Genaue Abhängigkeitsversionen
└── crates/
    ├── disktest-core/          # Geteilte Kernbibliothek
    │   └── src/
    │       ├── engine.rs       # Test-Engine (Schreiben/Verifizieren, Pause/Resume, Direct I/O)
    │       ├── patterns.rs     # Muster: 0x00, 0xFF, 0xAA, 0x55, Random (ChaCha8Rng mit Seed)
    │       ├── file_manager.rs # Dynamische Dateinamen (disktest_001.dat bis 6-stellig) & Migration
    │       ├── file_analyzer.rs# Muster-Erkennung, Kategorisierung, Lückenfüllung & Expansion
    │       ├── session.rs      # Atomare JSON-Session-Persistenz (kompatibel mit v1) & Laufwerk-Scan
    │       ├── settings.rs     # Persistente Benutzereinstellungen (settings.json)
    │       ├── disk_info.rs    # Laufwerksinformationen & Formatierung
    │       ├── logger.rs       # Datei-Logger (disktest_YYYYMMDD_HHMMSS.log)
    │       ├── error.rs        # Typisierte Fehler (thiserror)
    │       └── platform/       # Windows (FILE_FLAG_NO_BUFFERING, Cache-Flush) & POSIX
    ├── disktest-cli/           # Kommandozeilen-Programm (`disktest`)
    └── disktest-gui/           # Desktop-GUI (`disktest-gui`, egui/eframe + rfd)
```

## Features

- **5 Testmuster:** `0x00`, `0xFF`, `0xAA`, `0x55`, `Random` (reproduzierbar via `ChaCha8Rng`-Seed inkl. O(1)-Sprung bei Resume)
- **Direct I/O & Cache-Flush:** Unter Windows `FILE_FLAG_NO_BUFFERING` + sektor-ausgerichtete Buffer (`AlignedBuffer`), `K32EmptyWorkingSet` + `FlushFileBuffers`; unter Linux `posix_fadvise(POSIX_FADV_DONTNEED)`
- **Pause/Resume & atomare Sessions:** Speichert `disktest_session.json` atomar (`.tmp` + `sync_all` + `rename`), kompatibel mit dem bisherigen Format (Version 1)
- **Automatische Recovery:** Erkennung verwaister Testdateien, Kategorisierung (vollständig / zu klein / beschädigt), Datei-Expansion und automatisches Füllen von Lücken
- **CLI & GUI:** Beide Oberflächen nutzen dieselbe `disktest-core`-Engine

## Voraussetzungen

- Rust-Toolchain (`rustc` / `cargo`, getestet mit `1.92.0`)
- Unter Windows: MSVC Build Tools (Visual Studio 2022 Build Tools mit C++-Workload)

## Build & Tests

```powershell
# Wenn link.exe nicht im PATH liegt (Windows Build Tools):
cmd /c "`"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && cargo build --workspace --release"

# Tests ausführen
cargo test --workspace

# Linting
cargo clippy --workspace --all-targets
```

Nach dem Release-Build liegen die eigenständigen Binaries unter:
- `target\release\disktest.exe` (CLI)
- `target\release\disktest-gui.exe` (GUI)

## GUI starten

```powershell
.\target\release\disktest-gui.exe
```

Tastenkürzel in der GUI:
- `Ctrl+S` – Start / Fortsetzen
- `Ctrl+P` – Pause
- `Esc` – Stop (mit Bestätigung)
- `Ctrl+L` – Log leeren
- `Ctrl+Q` – Beenden

## CLI-Verwendung

```powershell
# Verfügbare Laufwerke oder Details zu einem Pfad anzeigen
disktest info
disktest info D:\ --json

# Neuen Test starten (50 GB, 1 GB Dateien, alle 5 Muster)
# Hinweis: In PowerShell die Musterliste in Anführungszeichen setzen
disktest run D:\ --size-gb 50 --file-size-mb 1024 --patterns '00,ff,aa,55,rnd'

# Ganzes Laufwerk testen und Logs im Benutzerordner ablegen
disktest run D:\ --whole-drive --log-in-userdir

# Unterbrochene Session fortsetzen (z.B. nach Ctrl+C)
disktest resume D:\

# Nach Sessions und verwaisten Dateien auf allen Laufwerken scannen
disktest scan --depth one

# Vorhandene Testdateien analysieren
disktest analyze D:\ --file-size-mb 1024

# Session aus verwaisten Dateien rekonstruieren (optional Lücken füllen & Dateien vergrößern)
disktest recover D:\ --file-size-mb 1024 --expand-smaller --fill-gaps --start

# Testdateien löschen
disktest clean D:\
disktest clean D:\ --include-session --yes
```

Alle Hauptbefehle unterstützen `--json` für maschinenlesbare Ausgabe (bei `run`/`resume` als NDJSON-Stream).

### Exit-Codes der CLI

| Code | Bedeutung |
|------|-----------|
| `0` | Erfolgreich abgeschlossen, 0 Fehler |
| `1` | Kritischer Fehler / ungültige Eingabe |
| `2` | Test abgeschlossen, aber Verifikations-/IO-Fehler gefunden |
| `130` | Durch `Ctrl+C` unterbrochen (Session wurde gespeichert) |
